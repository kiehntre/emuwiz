//! Keeping a PCSX2 Cheat Finder session's progress, when the player asks.
//!
//! The session played on copies of the player's memory cards. Before it
//! started, each of the player's cards was read once ([`Baseline`]: the
//! card's SHA-256 and every save's fingerprint, by the Save Manager's own
//! reader). At close, after PCSX2 has stopped, the session's copy is compared
//! with that reading: the saves it added or changed are the session's
//! progress.
//!
//! Saves are always merged one by one into the player's card **as it is
//! now**, by the Save Manager's existing machinery: the save is exported from
//! the session's card, imported into a verified copy of the player's card
//! (every other save checked byte for byte; PCSX2's error-correction bytes
//! kept right), and that copy is put on the player's card by the Save
//! Manager's guarded restore (operation lock, process scan, a verified backup
//! of the player's card as it was, a journal, one atomic exchange, Undo).
//! Saves made on the player's card since the session began stay.
//!
//! - A changed save whose name carries this disc's product code, and whose
//!   copy on the player's card is still as it was at the start, is this
//!   game's progress and is merged at close.
//! - Any other changed save (another code, no code), a save the player's card
//!   also changed since the start (a conflict), or a session card that cannot
//!   be read in full is never written by itself. The session's card is kept
//!   as a verified Save Manager backup (the recovery copy), the saves are
//!   listed in a [`Recovery`] record, and the session folder is kept. The
//!   player then chooses: [`recover_saves`] merges chosen saves (a conflict
//!   only with an explicit choice of the session's copy), [`discard`] closes
//!   the record, and [`replace_whole_card`] is the last resort, which puts
//!   the entire session card in place of the player's card.
//!
//! Saves deleted in the session are never deleted from the player's card.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cheat_finder::leftovers::UNKEPT_PROGRESS;
use crate::cheat_finder::standalone::Progress;
use crate::memory_card_manager::backup::{
    BackupKind, backup_card_reusing, load_backup, verify_backup,
};
use crate::memory_card_manager::restore::{self, Places, Restored};
use crate::memory_card_manager::retention;
use crate::memory_card_manager::{
    CardError, CardHealth, export_save, import_save_into_copy, import_save_into_copy_replacing,
    product_code_and_region, read_card_bytes, read_card_with_fingerprints, sha256_hex,
};
use crate::save_library::storage::Guard;
use crate::save_snapshots::tree_restore::safety::QuiescenceProvider;
use crate::save_snapshots::tree_restore::safety::RestoreSpaceProvider;

/// One of the player's cards as it was before the session started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    pub card: PathBuf,
    pub sha256: Option<String>,
    /// Save name to fingerprint.
    pub saves: BTreeMap<String, String>,
}

impl Baseline {
    /// Reads `card`. Read-only.
    pub fn of(card: &Path) -> Result<Self, String> {
        let (report, saves) =
            read_card_with_fingerprints(card).map_err(|e| format!("{}: {e}", card.display()))?;
        Ok(Self {
            card: card.to_path_buf(),
            sha256: report.sha256,
            saves,
        })
    }
}

/// A save the session added or changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedSave {
    pub name: String,
    /// Not on the player's card when the session started.
    pub new: bool,
    /// The product code in the save's name, if it has one.
    pub product_code: Option<String>,
    /// The title the game wrote into the save.
    pub title: Option<String>,
    /// Its name carries this disc's product code.
    pub this_game: bool,
    /// The session's copy, as fingerprinted at close.
    pub fingerprint: String,
    /// When the game last wrote it, as stored on the card.
    #[serde(default)]
    pub modified: Option<String>,
}

impl ChangedSave {
    /// The save in words, with why it was not merged by itself.
    pub fn words(&self, serial: &str, conflict: bool) -> String {
        let what = if self.new { "new" } else { "changed" };
        let title = self
            .title
            .as_deref()
            .map(|t| format!(" “{t}”"))
            .unwrap_or_default();
        let mut why = Vec::new();
        if conflict {
            why.push("your card's copy also changed since the session began".to_string());
        }
        if !self.this_game {
            why.push(match &self.product_code {
                Some(code) => format!("made under {code}, not {serial}"),
                None => "its name carries no product code".to_string(),
            });
        }
        let why = if why.is_empty() {
            String::new()
        } else {
            format!("; {}", why.join("; "))
        };
        format!("{}{title} ({what}{why})", self.name)
    }
}

/// What the session changed on one card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub changed: Vec<ChangedSave>,
    /// On the player's card at the start, gone from the session's copy.
    pub removed: Vec<String>,
    /// The session's copy was read in full by both readers.
    pub trusted: bool,
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn is_this_game(name: &str, product_code: Option<&str>, serial: &str) -> bool {
    let serial = compact(serial);
    !serial.is_empty()
        && (product_code.is_some_and(|code| compact(code) == serial)
            || compact(name).contains(&serial))
}

/// Compares the session's copy of a card with the reading taken before the
/// session. Read-only.
pub fn compare(
    baseline: &Baseline,
    session_card: &Path,
    serial: &str,
) -> Result<Comparison, String> {
    let (report, now) = read_card_with_fingerprints(session_card)
        .map_err(|e| format!("the session's card cannot be read: {e}"))?;
    let trusted = report.health == CardHealth::Healthy
        && report.readers_agree != Some(false)
        && report.saves.iter().all(|s| now.contains_key(&s.name));
    let mut changed = Vec::new();
    for save in &report.saves {
        let before = baseline.saves.get(&save.name);
        let after = now.get(&save.name);
        if before.is_some() && before == after {
            continue;
        }
        let product_code = save
            .product_code
            .clone()
            .or_else(|| product_code_and_region(&save.name).0);
        changed.push(ChangedSave {
            this_game: is_this_game(&save.name, product_code.as_deref(), serial),
            new: before.is_none(),
            title: save.title.clone(),
            modified: save.modified.clone(),
            fingerprint: after.cloned().unwrap_or_default(),
            name: save.name.clone(),
            product_code,
        });
    }
    let removed = baseline
        .saves
        .keys()
        .filter(|name| report.save(name).is_none())
        .cloned()
        .collect();
    Ok(Comparison {
        changed,
        removed,
        trusted,
    })
}

/// Saves put on the player's card in one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub card: PathBuf,
    pub saves: Vec<String>,
    /// The player's card as it was, verified, in the Save Manager's backups.
    pub previous: Option<PathBuf>,
    /// Undo of the whole change goes through this journal, while the card
    /// is exactly as the change left it.
    pub journal: PathBuf,
    /// Undo of single saves of this change goes through this record.
    pub undo: Option<PathBuf>,
    /// What else happened, such as a recovery copy removed.
    pub note: Option<String>,
}

/// Saves waiting for the player's choice, and the recovery copy they are
/// in. Rewritten (never in place) as saves are recovered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    pub serial: String,
    /// The player's card they would go onto.
    pub card: PathBuf,
    pub baseline: Baseline,
    /// The Save Manager backup record of the session's card.
    pub session_backup: PathBuf,
    pub saves: Vec<ChangedSave>,
    /// Saves recovered so far.
    #[serde(default)]
    pub recovered: Vec<String>,
    /// The player closed this recovery.
    #[serde(default)]
    pub discarded: bool,
    /// The recovery copy was made for this recovery (not an identical
    /// backup that was already there), so it goes when the recovery ends.
    #[serde(default)]
    pub copy_made: bool,
    /// Saves of the same session merged by themselves when it ended.
    #[serde(default)]
    pub kept_automatically: Vec<String>,
}

impl Recovery {
    /// Saves still waiting.
    pub fn remaining(&self) -> Vec<&ChangedSave> {
        if self.discarded {
            return Vec::new();
        }
        self.saves
            .iter()
            .filter(|s| !self.recovered.contains(&s.name))
            .collect()
    }
}

/// Where kept saves go and how the change is guarded.
pub struct Keeping<'a> {
    /// The game's PlayStation 2 serial, e.g. `SCUS-97472`.
    pub serial: String,
    /// An existing private folder for exported saves and new cards.
    pub work: PathBuf,
    /// The Save Manager's backup folder: the player's card before each
    /// change, the card put on it, and the recovery copy.
    pub card_backups: PathBuf,
    /// The Save Manager's journal folder (Undo).
    pub journals: PathBuf,
    /// An existing private folder for recovery records.
    pub records: PathBuf,
    pub guard: &'a Guard,
    pub quiescence: &'a dyn QuiescenceProvider,
    /// Free space before anything is written.
    pub space: &'a dyn RestoreSpaceProvider,
    /// Automatic backups kept of each card (the save-backup setting).
    pub keep_automatic: usize,
    pub unix_seconds: u64,
}

impl Keeping<'_> {
    fn places(&self) -> Places {
        Places {
            backups: self.card_backups.clone(),
            journals: self.journals.clone(),
        }
    }
}

fn plain(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn stem(card: &Path) -> String {
    card.file_stem()
        .map(|s| plain(&s.to_string_lossy()))
        .unwrap_or_default()
}

fn valid_serial(serial: &str) -> bool {
    serial.len() >= 4
        && serial
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Puts the card `candidate` on `card` through the Save Manager's guarded
/// restore. `candidate` is first kept as a verified Save Manager backup.
///
/// Room for the new card's backup, the card's own backup and the staged card
/// is checked first. The new card's backup is only a way in: once the restore
/// is done it is removed again, unless it was an identical backup that was
/// already there (after a failed restore it stays as an automatic backup). Then older automatic backups go under the
/// retention policy.
///
/// `seen` is the SHA-256 of the player's card when `candidate` was worked out
/// from it: if the card is anything else now, nothing is written, because
/// putting `candidate` there would drop what changed in between.
fn put_card(
    candidate: &Path,
    card: &Path,
    seen: Option<&str>,
    keeping: &Keeping<'_>,
) -> Result<Restored, String> {
    let size = std::fs::metadata(candidate)
        .map_err(|e| format!("{}: {e}", candidate.display()))?
        .len();
    retention::ensure_space(keeping.space, &keeping.card_backups, size.saturating_mul(3))
        .map_err(|e| e.to_string())?;
    let (backup, made) = backup_card_reusing(
        candidate,
        &keeping.card_backups,
        BackupKind::Automatic,
        keeping.space,
    )
    .map_err(|e| e.to_string())?;
    let done = restore::preview(&backup.record_file(), Some(card), keeping.guard)
        .and_then(|preview| {
            if seen.is_some() && preview.card_sha256() != seen {
                return Err(CardError::Refused(CHANGED_MEANWHILE.into()));
            }
            restore::restore_with(
                &preview,
                &keeping.places(),
                keeping.guard,
                keeping.quiescence,
            )
        })
        .map_err(|e| e.to_string());
    // Only after a finished change: an interrupted one may still need it.
    if made && done.is_ok() {
        let way_in = retention::BackupUse {
            backup,
            holds: Vec::new(),
        };
        let _ = retention::delete(&keeping.card_backups, &way_in);
    }
    if done.is_ok() {
        tidy(keeping);
    }
    done
}

/// Said when the session's saves wait because the emulator did not leave by
/// itself.
pub const STOPPED_BY_EMUWIZ: &str = " PCSX2 did not shut down normally (it crashed or had to be \
    stopped), and a save it was still writing could be incomplete, so nothing was put on your \
    card by itself: look at the saves and choose.";

/// Said when the player's card changed while a change to it was prepared.
pub const CHANGED_MEANWHILE: &str = "your card changed while this was being prepared, so nothing \
    was written; try again";

/// SHA-256 of the card file as it is now.
fn card_sha256(card: &Path) -> Result<String, String> {
    read_card_bytes(card)
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|e| format!("{}: {e}", card.display()))
}

/// Every unresolved recovery's copy, with its record: these stay.
///
/// A recovery that cannot be shown (its card is unreadable now, or its
/// record is damaged) holds its copy all the same: the copy is named in the
/// record, read as leniently as it takes. Only a record the player closed, or
/// one with every save recovered, lets go.
pub fn recovery_holds(records: &Path) -> Vec<(PathBuf, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(records) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|e| e == "json")
                && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        })
        .filter_map(|record| {
            let copy = match load_recovery(&record) {
                Ok(recovery) if recovery.remaining().is_empty() => return None,
                Ok(recovery) => recovery.session_backup,
                Err(_) => {
                    let text = std::fs::read(&record).ok()?;
                    let loose: serde_json::Value = serde_json::from_slice(&text).ok()?;
                    PathBuf::from(loose.get("session_backup")?.as_str()?)
                }
            };
            Some((copy, record))
        })
        .collect()
}

/// Removes automatic backups beyond the retention policy; anything Undo or
/// a waiting recovery needs stays.
fn tidy(keeping: &Keeping<'_>) {
    let uses = retention::survey(&keeping.places(), &all_holds(&keeping.records));
    retention::prune(&keeping.card_backups, &uses, keeping.keep_automatic);
}

/// Removes this recovery's copy when it was made for it and nothing else
/// (another waiting recovery, an Undo) still needs it. Says what happened.
fn remove_copy(record: &Path, recovery: &Recovery, keeping: &Keeping<'_>) -> String {
    if !recovery.copy_made {
        return "The session's card was an identical backup already in the Save Manager; it stays."
            .into();
    }
    let holds: Vec<(PathBuf, retention::Hold)> = all_holds(&keeping.records)
        .into_iter()
        .filter(|(_, hold)| *hold != retention::Hold::Recovery(record.to_path_buf()))
        .collect();
    let uses = retention::survey(&keeping.places(), &holds);
    match uses
        .iter()
        .find(|u| u.backup.record_file() == recovery.session_backup)
    {
        None => "The session's card copy was already gone.".into(),
        Some(used) => match retention::delete(&keeping.card_backups, used) {
            Ok(bytes) => format!(
                "The session's card copy was removed ({:.1} MB freed).",
                bytes as f64 / 1_048_576.0
            ),
            Err(why) => format!("The session's card copy stays: {why}."),
        },
    }
}

/// Merges the saves `names` from `source` into the player's card as it is
/// now: a copy with them added (or, where the card has a save of that name,
/// replacing it) is made and checked, then put in place.
///
/// `checked` is the hash of the card as the conflict check read it. When it
/// is given and the card is no longer that, nothing is written: another
/// program saved in between, and the player has not chosen to overwrite
/// that newer progress.
fn merge(
    source: &Path,
    card: &Path,
    names: &[String],
    checked: Option<&str>,
    keeping: &Keeping<'_>,
) -> Result<Kept, String> {
    // Hashed before it is read: a card that changes from here on is refused
    // at the write.
    let seen = card_sha256(card)?;
    if checked.is_some_and(|checked| checked != seen) {
        return Err(format!(
            "{} changed after it was checked for conflicts, so nothing was written; try again",
            card.display()
        ));
    }
    let (_, on_card) =
        read_card_with_fingerprints(card).map_err(|e| format!("{}: {e}", card.display()))?;
    let tag = format!("{}-kept-{}", stem(card), keeping.unix_seconds);
    let mut current = card.to_path_buf();
    for (n, name) in names.iter().enumerate() {
        let psu = keeping.work.join(format!("{tag}-{n}.psu"));
        export_save(source, name, &psu).map_err(|e| format!("{name}: {e}"))?;
        let next = keeping.work.join(format!("{tag}-{n}.ps2"));
        if on_card.contains_key(name) {
            import_save_into_copy_replacing(&current, &psu, &next)
        } else {
            import_save_into_copy(&current, &psu, &next)
        }
        .map_err(|e| format!("{name}: {e}"))?;
        current = next;
    }
    let (_, merged) = read_card_with_fingerprints(source).map_err(|e| e.to_string())?;
    let done = put_card(&current, card, Some(&seen), keeping)?;
    let undo = done.previous.as_ref().and_then(|previous| {
        let record = UndoRecord {
            card: card.to_path_buf(),
            card_before: record_path_of(previous),
            saves: names
                .iter()
                .map(|name| UndoSave {
                    name: name.clone(),
                    before: on_card.get(name).cloned(),
                    after: merged.get(name).cloned().unwrap_or_default(),
                })
                .collect(),
            undone: Vec::new(),
        };
        write_undo_record(keeping, &record).ok()
    });
    Ok(Kept {
        card: card.to_path_buf(),
        saves: names.to_vec(),
        previous: done.previous,
        journal: done.journal,
        undo,
        note: None,
    })
}

fn write_new_record(keeping: &Keeping<'_>, recovery: &Recovery) -> Result<PathBuf, String> {
    let path = keeping.records.join(format!(
        "{}-{}-{}.json",
        keeping.unix_seconds,
        plain(&recovery.serial),
        stem(&recovery.card)
    ));
    write_private(&path, recovery)?;
    Ok(path)
}

/// Writes `value` to `path`, which must not exist, 0600, flushed.
fn write_private<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(&text)
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Replaces the record at `path` with `value`: written beside it under a new
/// name, then renamed over it.
fn rewrite_record<T: Serialize>(path: &Path, value: &T, unix_seconds: u64) -> Result<(), String> {
    let mut staged = path.as_os_str().to_os_string();
    staged.push(format!(".{unix_seconds}.{}.new", std::process::id()));
    let staged = PathBuf::from(staged);
    write_private(&staged, value)?;
    std::fs::rename(&staged, path).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        format!("{}: {e}", path.display())
    })
}

/// Kept saves in words.
pub fn describe_kept(kept: &Kept) -> String {
    let previous = kept
        .previous
        .as_ref()
        .map(|p| format!("your card as it was is backed up as {}; ", p.display()))
        .unwrap_or_default();
    format!(
        "Kept {} on {} ({previous}Undo uses {}).",
        kept.saves.join(", "),
        kept.card.display(),
        kept.journal.display()
    )
}

/// Whether the session's card is still byte for byte the player's card as the
/// session began with it (so nothing it could hold is lost).
fn session_card_unchanged(progress: &Progress, baseline: &Baseline) -> bool {
    baseline
        .sha256
        .as_deref()
        .is_some_and(|began| card_sha256(&progress.session_file).is_ok_and(|now| now == began))
}

/// Whether the player's card holds a different copy of `name` now than at
/// the start of the session.
fn conflicts(baseline: &Baseline, now: &BTreeMap<String, String>, name: &str) -> bool {
    now.get(name) != baseline.saves.get(name)
}

/// Keeps the session's progress on one card. `Ok` says what was kept (or
/// that nothing changed); `Err` says what is waiting for the player's choice
/// and where it is kept, and so keeps the session folder.
pub fn keep_progress(
    progress: &Progress,
    baseline: &Baseline,
    keeping: &Keeping<'_>,
) -> Result<String, String> {
    if !valid_serial(&keeping.serial) {
        return Err("this game has no PlayStation 2 serial to tell its saves by".into());
    }
    if baseline.card != progress.original {
        return Err("this card was not read before the session; nothing was written".into());
    }
    let comparison = compare(baseline, &progress.session_file, &keeping.serial)?;
    let removed = if comparison.removed.is_empty() {
        String::new()
    } else {
        format!(
            " Saves deleted in the session stay on your card: {}.",
            comparison.removed.join(", ")
        )
    };
    if comparison.changed.is_empty() {
        // An empty list is only "nothing changed" when the card was read in
        // full, or is still exactly the card the session began with. A card
        // damaged by a crash or an interrupted save can read as no saves at
        // all: that is not a success, and the session folder (the only copy
        // of the progress) must stay.
        if !comparison.trusted && !session_card_unchanged(progress, baseline) {
            // The caller names the card (`Memory card 1: ...`) once.
            return Err(
                "the session's card was not read in full, so what it holds could not be \
                 compared or kept. Nothing was written to your card; the session folder is \
                 kept with the session's card in it."
                    .to_string(),
            );
        }
        return Ok(format!(
            "{}: no save changed in the session, so nothing was kept.{removed}",
            progress.label
        ));
    }
    // The player's card as it is now, with the hash of the very bytes the
    // conflict check below reads: a merge is bound to this version.
    let read_now = read_card_with_fingerprints(&progress.original).ok();
    let checked_sha = read_now
        .as_ref()
        .and_then(|(report, _)| report.sha256.clone());
    let now = read_now.map(|(_, saves)| saves);
    let conflict = |name: &str| {
        now.as_ref()
            .is_none_or(|now| conflicts(baseline, now, name))
    };
    let (mine, mut waiting): (Vec<_>, Vec<_>) = comparison.changed.iter().cloned().partition(|s| {
        progress.left_by_itself && comparison.trusted && s.this_game && !conflict(&s.name)
    });
    let mut kept_text = String::new();
    let mut failure = String::new();
    let mut kept_automatically = Vec::new();
    if !mine.is_empty() {
        let names: Vec<String> = mine.iter().map(|s| s.name.clone()).collect();
        match merge(
            &progress.session_file,
            &progress.original,
            &names,
            checked_sha.as_deref(),
            keeping,
        ) {
            Ok(kept) => {
                kept_text = describe_kept(&kept);
                kept_automatically = kept.saves;
            }
            Err(why) => {
                failure = format!(" Keeping this game's saves stopped at an error: {why}.");
                waiting.extend(mine);
            }
        }
    }
    if waiting.is_empty() {
        return Ok(format!("{kept_text}{removed}"));
    }
    let (backup, copy_made) = backup_card_reusing(
        &progress.session_file,
        &keeping.card_backups,
        BackupKind::RecoveryCopy,
        keeping.space,
    )
    .map_err(|e| {
        format!(
            "{kept_text}{failure} The session's card could not be kept in the Save Manager \
             ({e}); the session folder is kept with it."
        )
    })?;
    let record = write_new_record(
        keeping,
        &Recovery {
            serial: keeping.serial.clone(),
            card: progress.original.clone(),
            baseline: baseline.clone(),
            session_backup: backup.record_file(),
            saves: waiting.clone(),
            recovered: Vec::new(),
            discarded: false,
            copy_made,
            kept_automatically,
        },
    )
    .map_err(|e| {
        format!(
            "{kept_text}{failure} The waiting saves could not be listed ({e}); the session's \
             card is in the Save Manager's backups as {}.",
            backup.backup_file.display()
        )
    })?;
    let unreadable = if !progress.left_by_itself {
        STOPPED_BY_EMUWIZ
    } else if comparison.trusted {
        ""
    } else {
        " The session's card could not be read in full, so nothing on it was kept by itself."
    };
    let names = waiting
        .iter()
        .map(|s| s.words(&keeping.serial, conflict(&s.name)))
        .collect::<Vec<_>>()
        .join("; ");
    // The recovery copy is verified and kept until the player decides, so
    // the session folder is not needed for these saves.
    Ok(format!(
        "{kept_text}{failure}{unreadable} Waiting for your decision: {names}. Nothing is lost: \
         the session's card is kept as a recovery copy until you decide, in the Save Manager \
         (Cheat Finder saves) or with emuwiz-cli cheat-finder keep-saves --record {} \
         (copy: {}).{removed}",
        record.display(),
        backup.backup_file.display()
    ))
}

/// What a session that keeps progress notes in its own folder at the start
/// ([`UNKEPT_PROGRESS`]), so that its saves can still be offered if it never
/// reaches its close (a crash, a power cut).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub serial: String,
    pub cards: Vec<IntentCard>,
}

/// One card of an [`Intent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentCard {
    pub session_file: PathBuf,
    pub original: PathBuf,
    pub label: String,
    pub baseline: Baseline,
}

/// Leaves the note in the session folder.
pub fn write_intent(session_folder: &Path, intent: &Intent) -> Result<PathBuf, String> {
    let path = session_folder.join(UNKEPT_PROGRESS);
    write_private(&path, intent)?;
    Ok(path)
}

/// A session folder that was left behind still holds saves the player asked
/// to keep: every changed save on its cards is put with the saves waiting for
/// the player's decision (a verified recovery copy and a record; the player's
/// own card is not touched, and nothing is merged, because the session did
/// not end by itself). Then the note is put aside, so the folder may be
/// removed. Says what was found; `Ok(None)`: the folder has no such note.
pub fn offer_leftover(folder: &Path, keeping: &Keeping<'_>) -> Result<Option<String>, String> {
    let note = folder.join(UNKEPT_PROGRESS);
    match std::fs::symlink_metadata(&note) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(format!("{} is not a plain file", note.display())),
        Err(_) => return Ok(None),
    }
    let text = std::fs::read(&note).map_err(|e| format!("{}: {e}", note.display()))?;
    let intent: Intent =
        serde_json::from_slice(&text).map_err(|e| format!("{}: {e}", note.display()))?;
    let inside = std::fs::canonicalize(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut said = Vec::new();
    for card in &intent.cards {
        match std::fs::symlink_metadata(&card.session_file) {
            Err(_) => {
                said.push(format!("{}: the session's card is gone.", card.label));
                continue;
            }
            Ok(meta) if !meta.is_file() => {
                return Err(format!(
                    "{} is not a plain file",
                    card.session_file.display()
                ));
            }
            Ok(_) => {}
        }
        if !std::fs::canonicalize(&card.session_file).is_ok_and(|real| real.starts_with(&inside)) {
            return Err(format!(
                "{} is not inside the session folder",
                card.session_file.display()
            ));
        }
        let progress = Progress {
            session_file: card.session_file.clone(),
            original: card.original.clone(),
            label: card.label.clone(),
            left_by_itself: false,
        };
        let keeping = Keeping {
            serial: intent.serial.clone(),
            work: keeping.work.clone(),
            card_backups: keeping.card_backups.clone(),
            journals: keeping.journals.clone(),
            records: keeping.records.clone(),
            guard: keeping.guard,
            quiescence: keeping.quiescence,
            space: keeping.space,
            keep_automatic: keeping.keep_automatic,
            unix_seconds: keeping.unix_seconds,
        };
        said.push(
            keep_progress(&progress, &card.baseline, &keeping)
                .map_err(|why| format!("{}: {why}", card.label))?,
        );
    }
    // Only now: everything it held is in the Save Manager.
    let aside = folder.join(format!(
        "keep-progress.offered-{}.json",
        keeping.unix_seconds
    ));
    std::fs::rename(&note, &aside).map_err(|e| format!("{}: {e}", note.display()))?;
    Ok(Some(format!(
        "A Cheat Finder session that was keeping progress did not end normally. {}",
        said.join(" ")
    )))
}

/// Read-only: the cards of a session folder (one with the
/// [`UNKEPT_PROGRESS`] note) that cannot be read in full and are not exactly
/// as the session began them, so their progress can be neither compared nor
/// kept. Each is a line saying which card and why. Writes nothing, so it is
/// safe on a folder that cannot be proven unused. Empty: no such card, or
/// no note, or the note cannot be read.
pub fn unreadable_session_cards(folder: &Path) -> Vec<String> {
    let note = folder.join(UNKEPT_PROGRESS);
    if !std::fs::symlink_metadata(&note).is_ok_and(|m| m.is_file()) {
        return Vec::new();
    }
    let Ok(text) = std::fs::read(&note) else {
        return Vec::new();
    };
    let Ok(intent) = serde_json::from_slice::<Intent>(&text) else {
        return Vec::new();
    };
    let Ok(inside) = std::fs::canonicalize(folder) else {
        return Vec::new();
    };
    intent
        .cards
        .iter()
        .filter(|card| {
            std::fs::symlink_metadata(&card.session_file).is_ok_and(|m| m.is_file())
                && std::fs::canonicalize(&card.session_file)
                    .is_ok_and(|real| real.starts_with(&inside))
        })
        .filter_map(|card| {
            let unchanged =
                card.baseline.sha256.as_deref().is_some_and(|began| {
                    card_sha256(&card.session_file).is_ok_and(|now| now == began)
                });
            match compare(&card.baseline, &card.session_file, &intent.serial) {
                Ok(comparison) if comparison.trusted || unchanged => None,
                Ok(comparison) if !comparison.changed.is_empty() => None,
                _ => Some(format!(
                    "{}: the session's card was not read in full, so what it holds could not \
                     be compared or kept. Nothing was written to your card; the session \
                     folder is kept with the session's card in it.",
                    card.label
                )),
            }
        })
        .collect()
}

/// Where recovery records are kept: beside the saved cheats.
pub fn default_records_dir() -> Result<PathBuf, String> {
    crate::cheat_finder::cheat_store::CheatStore::default_root().map(|root| root.join(RECORDS))
}

/// The recovery folder's name under the cheat store.
pub const RECORDS: &str = "kept-progress";

/// One recovery record found in the folder.
#[derive(Debug, Clone)]
pub struct Listed {
    pub record: PathBuf,
    /// The recovery and its saves against the card now, or why it cannot be
    /// read (shown, never hidden).
    pub state: Result<(Recovery, Vec<Recoverable>), String>,
}

/// Every recovery in `dir` with saves still waiting, newest first. A record
/// that cannot be read is listed with the reason. Read-only.
pub fn waiting_recoveries(dir: &Path) -> Vec<Listed> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<Listed> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|e| e == "json")
                && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        })
        .filter_map(|record| {
            let state = recoverable(&record);
            match &state {
                Ok((recovery, _)) if recovery.remaining().is_empty() => None,
                _ => Some(Listed { record, state }),
            }
        })
        .collect();
    found.sort_by(|a, b| b.record.cmp(&a.record));
    found
}

/// Runs `f` with a new private work folder under `records`, removed again
/// afterwards (it holds only exported copies; what was written is in the
/// Save Manager's backups and journals).
pub fn with_work_folder<T>(
    records: &Path,
    unix_seconds: u64,
    f: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(records)
        .map_err(|e| format!("{}: {e}", records.display()))?;
    let work = records.join(format!("work-{unix_seconds}-{}", std::process::id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&work)
        .map_err(|e| format!("{}: {e}", work.display()))?;
    let result = f(&work);
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// Reads a recovery record.
pub fn load_recovery(record: &Path) -> Result<Recovery, String> {
    let text = std::fs::read(record).map_err(|e| format!("{}: {e}", record.display()))?;
    serde_json::from_slice(&text).map_err(|e| format!("{}: {e}", record.display()))
}

/// The recovery copy, after checking it still matches its Save Manager
/// record.
fn recovery_copy(recovery: &Recovery) -> Result<PathBuf, String> {
    let check = verify_backup(&recovery.session_backup).map_err(|e| e.to_string())?;
    if !check.backup_intact {
        return Err(format!(
            "the recovery copy in the Save Manager no longer matches its record: {}",
            check.detail
        ));
    }
    Ok(load_backup(&recovery.session_backup)
        .map_err(|e| e.to_string())?
        .backup_file)
}

/// One waiting save as the player's card is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recoverable {
    pub save: ChangedSave,
    /// The player's card holds a different copy now than at the start.
    pub conflict: bool,
    /// The player's card already holds exactly the session's copy.
    pub already_there: bool,
}

/// The saves still waiting in `record`, against the player's card now.
/// Read-only.
pub fn recoverable(record: &Path) -> Result<(Recovery, Vec<Recoverable>), String> {
    recoverable_checked(record).map(|(recovery, list, _)| (recovery, list))
}

/// [`recoverable`], with the hash of the card as it was read for the
/// conflict check (nothing if it has none).
fn recoverable_checked(
    record: &Path,
) -> Result<(Recovery, Vec<Recoverable>, Option<String>), String> {
    let recovery = load_recovery(record)?;
    let (report, now) = read_card_with_fingerprints(&recovery.card)
        .map_err(|e| format!("{}: {e}", recovery.card.display()))?;
    let list = recovery
        .remaining()
        .into_iter()
        .map(|save| Recoverable {
            conflict: conflicts(&recovery.baseline, &now, &save.name),
            already_there: now.get(&save.name) == Some(&save.fingerprint),
            save: save.clone(),
        })
        .collect();
    Ok((recovery, list, report.sha256))
}

/// Merges the chosen waiting saves into the player's card as it is now. A
/// save whose copy on the card changed since the session began is merged
/// only when it is also in `use_session_copy` (the player chose the
/// session's copy over the card's; the card's copy stays in the backup made
/// first); otherwise nothing is written and the choice is explained.
pub fn recover_saves(
    record: &Path,
    names: &[String],
    use_session_copy: &[String],
    keeping: &Keeping<'_>,
) -> Result<Kept, String> {
    let (recovery, list, checked) = recoverable_checked(record)?;
    if names.is_empty() {
        return Err("choose at least one save to recover".into());
    }
    for name in names.iter().chain(use_session_copy) {
        let Some(item) = list.iter().find(|r| &r.save.name == name) else {
            return Err(format!("{name} is not waiting in this recovery"));
        };
        if !names.contains(name) {
            return Err(format!(
                "{name} is chosen with --use-session-copy but not to recover"
            ));
        }
        if item.already_there {
            return Err(format!(
                "{name} is already on your card exactly as the session left it"
            ));
        }
        if item.conflict && !use_session_copy.contains(name) {
            return Err(format!(
                "{name} changed on your card too since the session began, so nothing was \
                 written. Choose which copy to keep: the session's (recover it with \
                 --use-session-copy {name}; your card's copy is kept in the backup made \
                 first), or your card's (leave it, or discard this recovery)."
            ));
        }
    }
    let source = recovery_copy(&recovery)?;
    let mut kept = merge(&source, &recovery.card, names, checked.as_deref(), keeping)?;
    let mut updated = recovery;
    updated.recovered.extend(names.iter().cloned());
    rewrite_record(record, &updated, keeping.unix_seconds).map_err(|e| {
        format!(
            "{} (the saves were kept; the record was not updated: {e})",
            describe_kept(&kept)
        )
    })?;
    // Every save recovered and the card verified: the copy has done its job.
    if updated.remaining().is_empty() {
        kept.note = Some(remove_copy(record, &updated, keeping));
    }
    Ok(kept)
}

/// What discarding a recovery would remove: the recovery copy and its size,
/// when it was made for this recovery and nothing else needs it; otherwise
/// why it stays. Read-only.
pub fn discard_removes(
    record: &Path,
    places: &Places,
    records: &Path,
) -> Result<Result<(PathBuf, u64), String>, String> {
    let recovery = load_recovery(record)?;
    if !recovery.copy_made {
        return Ok(Err(
            "it is an identical backup that was already there, so it stays".into(),
        ));
    }
    let holds: Vec<(PathBuf, retention::Hold)> = all_holds(records)
        .into_iter()
        .filter(|(_, hold)| *hold != retention::Hold::Recovery(record.to_path_buf()))
        .collect();
    let uses = retention::survey(places, &holds);
    Ok(
        match uses
            .iter()
            .find(|u| u.backup.record_file() == recovery.session_backup)
        {
            None => Err("it is already gone".into()),
            Some(used) => match used.holds.first() {
                Some(hold) => Err(format!("it stays: {}", hold.words())),
                None => Ok((used.backup.backup_file.clone(), used.backup.size_bytes)),
            },
        },
    )
}

/// Closes the recovery: its saves are no longer offered, and its recovery
/// copy is removed when it was made for it and nothing else needs it. Your
/// card is not changed. Says what was removed.
pub fn discard(record: &Path, keeping: &Keeping<'_>) -> Result<String, String> {
    let mut recovery = load_recovery(record)?;
    recovery.discarded = true;
    rewrite_record(record, &recovery, keeping.unix_seconds)?;
    Ok(format!(
        "These saves are no longer offered; your card was not changed. {}",
        remove_copy(record, &recovery, keeping)
    ))
}

/// What putting the whole session card in place of the player's card would
/// take off it: saves on the card now that the recovery copy does not hold,
/// or holds differently. Read-only.
pub fn whole_card_losses(record: &Path) -> Result<Vec<String>, String> {
    let recovery = load_recovery(record)?;
    let source = recovery_copy(&recovery)?;
    let (_, session) = read_card_with_fingerprints(&source).map_err(|e| e.to_string())?;
    let (_, now) = read_card_with_fingerprints(&recovery.card)
        .map_err(|e| format!("{}: {e}", recovery.card.display()))?;
    Ok(now
        .iter()
        .filter(|(name, print)| session.get(*name) != Some(*print))
        .map(|(name, _)| name.clone())
        .collect())
}

/// The last resort: the entire recovery copy replaces the player's card.
/// `losses` must be exactly what [`whole_card_losses`] says now, as shown to
/// the player; the card as it was is kept in the backup made first.
pub fn replace_whole_card(
    record: &Path,
    losses: &[String],
    keeping: &Keeping<'_>,
) -> Result<Kept, String> {
    if whole_card_losses(record)? != losses {
        return Err("your card changed since the warning was shown; nothing was written".into());
    }
    let recovery = load_recovery(record)?;
    let source = recovery_copy(&recovery)?;
    let done = put_card(&source, &recovery.card, None, keeping)?;
    let mut updated = recovery;
    updated.recovered = updated.saves.iter().map(|s| s.name.clone()).collect();
    let kept = Kept {
        card: updated.card.clone(),
        saves: updated.recovered.clone(),
        previous: done.previous,
        journal: done.journal,
        undo: None,
        note: None,
    };
    rewrite_record(record, &updated, keeping.unix_seconds)
        .map_err(|e| format!("{} (the record was not updated: {e})", describe_kept(&kept)))?;
    let mut kept = kept;
    kept.note = Some(remove_copy(record, &updated, keeping));
    Ok(kept)
}

// ---------------------------------------------------------------------------
// Undo of single kept saves
// ---------------------------------------------------------------------------

/// One save a merge put on the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoSave {
    pub name: String,
    /// Its fingerprint on the card before the merge; `None`: it was new.
    pub before: Option<String>,
    /// Its fingerprint right after the merge.
    pub after: String,
}

/// What Undo of single saves of one merge needs: the card as it was before
/// (a Save Manager backup) and each save's fingerprints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoRecord {
    pub card: PathBuf,
    /// The Save Manager backup record of the card before the merge.
    pub card_before: PathBuf,
    pub saves: Vec<UndoSave>,
    #[serde(default)]
    pub undone: Vec<String>,
}

/// Whether one merged save can be undone now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoState {
    /// Still exactly as the merge left it.
    Available,
    /// Changed on the card since the merge: undoing it would lose that.
    ChangedSince,
    /// No longer on the card.
    Gone,
    Undone,
    /// The card as it was before is no longer kept.
    BackupGone,
}

impl UndoState {
    pub fn words(self) -> &'static str {
        match self {
            Self::Available => "can be undone",
            Self::ChangedSince => {
                "changed on the card since it was kept; undoing it replaces that newer progress \
                 with the earlier version (the card as it is now is backed up first)"
            }
            Self::Gone => "no longer on the card",
            Self::Undone => "undone",
            Self::BackupGone => {
                "the card as it was before is no longer kept, so it cannot be undone"
            }
        }
    }
}

/// Undo of one merge as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoAvailability {
    Available,
    Partly,
    Unavailable,
}

/// The folder for Undo records, inside the recovery folder.
const UNDO: &str = "undo";

fn record_path_of(backup_file: &Path) -> PathBuf {
    let mut name = backup_file.as_os_str().to_os_string();
    name.push(".json");
    PathBuf::from(name)
}

fn write_undo_record(keeping: &Keeping<'_>, record: &UndoRecord) -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt as _;
    let folder = keeping.records.join(UNDO);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .map_err(|e| format!("{}: {e}", folder.display()))?;
    let path = folder.join(format!(
        "{}-{}-{}.json",
        keeping.unix_seconds,
        std::process::id(),
        stem(&record.card)
    ));
    write_private(&path, record)?;
    Ok(path)
}

/// Reads an Undo record.
pub fn load_undo(record: &Path) -> Result<UndoRecord, String> {
    let text = std::fs::read(record).map_err(|e| format!("{}: {e}", record.display()))?;
    serde_json::from_slice(&text).map_err(|e| format!("{}: {e}", record.display()))
}

/// The card before the merge, if it is still kept intact.
fn card_before(record: &UndoRecord) -> Option<PathBuf> {
    let check = verify_backup(&record.card_before).ok()?;
    check
        .backup_intact
        .then(|| load_backup(&record.card_before).ok().map(|b| b.backup_file))
        .flatten()
}

/// A merge, each of its saves' state now, and the merge's as a whole.
pub type UndoStatus = (UndoRecord, Vec<(UndoSave, UndoState)>, UndoAvailability);

/// Each merged save's state now, and the merge's as a whole. Read-only.
pub fn undo_status(record: &Path) -> Result<UndoStatus, String> {
    let undo = load_undo(record)?;
    let (_, now) = read_card_with_fingerprints(&undo.card)
        .map_err(|e| format!("{}: {e}", undo.card.display()))?;
    let kept = card_before(&undo).is_some();
    let states: Vec<(UndoSave, UndoState)> = undo
        .saves
        .iter()
        .map(|save| {
            let state = if undo.undone.contains(&save.name) {
                UndoState::Undone
            } else {
                match now.get(&save.name) {
                    None => UndoState::Gone,
                    Some(_) if !kept => UndoState::BackupGone,
                    Some(print) if *print == save.after => UndoState::Available,
                    Some(_) => UndoState::ChangedSince,
                }
            };
            (save.clone(), state)
        })
        .collect();
    let available = states
        .iter()
        .filter(|(_, s)| *s == UndoState::Available)
        .count();
    let open = states
        .iter()
        .filter(|(_, s)| matches!(s, UndoState::Available | UndoState::ChangedSince))
        .count();
    // A save changed since can still be undone, with a warning: that is
    // "partly", never "not available".
    let whole = match (available, open) {
        (_, 0) => UndoAvailability::Unavailable,
        (a, o) if a == o => UndoAvailability::Available,
        _ => UndoAvailability::Partly,
    };
    Ok((undo, states, whole))
}

/// Merges that still have a save to show, newest first. Read-only.
pub fn kept_history(records: &Path) -> Vec<(PathBuf, Result<UndoStatus, String>)> {
    let Ok(entries) = std::fs::read_dir(records.join(UNDO)) else {
        return Vec::new();
    };
    let mut found: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "json")
                && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
        })
        .filter_map(|record| {
            let status = undo_status(&record);
            let shown = match &status {
                Ok((_, states, _)) => states
                    .iter()
                    .any(|(_, s)| matches!(s, UndoState::Available | UndoState::ChangedSince)),
                Err(_) => true,
            };
            shown.then_some((record, status))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found
}

/// Card-before backups an Undo can still use: one with a merged save that
/// is still on the card and not undone, whether or not it changed since
/// (the earlier version stays recoverable while the player plays on), or a
/// card that cannot be read, to be safe.
pub fn undo_holds(records: &Path) -> Vec<(PathBuf, retention::Hold)> {
    let Ok(entries) = std::fs::read_dir(records.join(UNDO)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|record| {
            let undo = load_undo(&record).ok()?;
            let usable = match read_card_with_fingerprints(&undo.card) {
                Ok((_, now)) => undo
                    .saves
                    .iter()
                    .any(|save| !undo.undone.contains(&save.name) && now.contains_key(&save.name)),
                Err(_) => true,
            };
            usable.then(|| (undo.card_before.clone(), retention::Hold::SaveUndo(record)))
        })
        .collect()
}

/// Every hold a Keep Progress record puts on a backup.
pub fn all_holds(records: &Path) -> Vec<(PathBuf, retention::Hold)> {
    let mut holds: Vec<(PathBuf, retention::Hold)> = recovery_holds(records)
        .into_iter()
        .map(|(backup, record)| (backup, retention::Hold::Recovery(record)))
        .collect();
    holds.extend(undo_holds(records));
    holds
}

/// Undoes the merge of the saves `names`: each goes back to what it was
/// before the merge (a save that was new is taken off), and every other save
/// on the card stays exactly as it is now, newer progress included. A save
/// that changed since the merge is undone only when it is also in
/// `even_if_changed` (the player chose to lose that newer progress).
pub fn undo_saves(
    record: &Path,
    names: &[String],
    even_if_changed: &[String],
    keeping: &Keeping<'_>,
) -> Result<Kept, String> {
    let (undo, states, _) = undo_status(record)?;
    if names.is_empty() {
        return Err("choose at least one save to undo".into());
    }
    for name in names {
        let Some((_, state)) = states.iter().find(|(s, _)| &s.name == name) else {
            return Err(format!("{name} was not kept by this change"));
        };
        match state {
            UndoState::Available => {}
            UndoState::ChangedSince if even_if_changed.contains(name) => {}
            UndoState::ChangedSince => {
                return Err(format!(
                    "{name} changed on the card since it was kept, so nothing was undone. To put \
                     back the earlier version anyway (losing that newer progress in this save \
                     only), choose it again with “even if changed”."
                ));
            }
            other => return Err(format!("{name}: {}", other.words())),
        }
    }
    let before = card_before(&undo).ok_or_else(|| UndoState::BackupGone.words().to_string())?;
    let (_, then) = read_card_with_fingerprints(&before).map_err(|e| e.to_string())?;
    let seen = card_sha256(&undo.card)?;
    let (_, now) = read_card_with_fingerprints(&undo.card)
        .map_err(|e| format!("{}: {e}", undo.card.display()))?;
    if let Some(deleted) = then
        .keys()
        .find(|name| !names.contains(name) && !now.contains_key(*name))
    {
        return Err(format!(
            "{deleted} was taken off the card after this change, and undoing from the earlier \
             card would bring it back; nothing was undone. The Save Manager's backups hold the \
             earlier card."
        ));
    }
    // The card before, with everything that changed on the card since then
    // (except the saves undone) brought in from the card as it is now.
    let tag = format!("{}-undo-{}", stem(&undo.card), keeping.unix_seconds);
    let mut current = before.clone();
    let mut on_current = then.clone();
    for (n, (name, print)) in now.iter().enumerate() {
        if names.contains(name) || then.get(name) == Some(print) {
            continue;
        }
        let psu = keeping.work.join(format!("{tag}-{n}.psu"));
        export_save(&undo.card, name, &psu).map_err(|e| format!("{name}: {e}"))?;
        let next = keeping.work.join(format!("{tag}-{n}.ps2"));
        if on_current.contains_key(name) {
            import_save_into_copy_replacing(&current, &psu, &next)
        } else {
            import_save_into_copy(&current, &psu, &next)
        }
        .map_err(|e| format!("{name}: {e}"))?;
        on_current.insert(name.clone(), print.clone());
        current = next;
    }
    // Checked save by save before anything is written.
    let (_, result) = read_card_with_fingerprints(&current).map_err(|e| e.to_string())?;
    let mut expected = now.clone();
    for name in names {
        match then.get(name) {
            Some(print) => expected.insert(name.clone(), print.clone()),
            None => expected.remove(name),
        };
    }
    if result != expected {
        return Err(
            "the card after the Undo would not be exactly what was asked; nothing was written"
                .into(),
        );
    }
    let done = put_card(&current, &undo.card, Some(&seen), keeping)?;
    let mut updated = undo.clone();
    updated.undone.extend(names.iter().cloned());
    let kept = Kept {
        card: undo.card.clone(),
        saves: names.to_vec(),
        previous: done.previous,
        journal: done.journal,
        undo: Some(record.to_path_buf()),
        note: None,
    };
    rewrite_record(record, &updated, keeping.unix_seconds)
        .map_err(|e| format!("Undone, but the record was not updated: {e}"))?;
    Ok(kept)
}

/// The retention setting for automatic backups: the save-backup setting, or
/// no removal at all when it cannot be read.
pub fn keep_setting() -> usize {
    crate::save_snapshots::destination::settings_path()
        .and_then(|path| crate::save_snapshots::destination::load(&path))
        .map(|settings| settings.keep)
        .unwrap_or(usize::MAX)
}

#[cfg(test)]
#[path = "keep_tests.rs"]
mod tests;
