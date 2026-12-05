//! What may become of memory-card backups: which are still needed, which the
//! person may delete, and which EmuWiz removes by itself.
//!
//! The rules are those of save backups ([`crate::save_snapshots::destination`]):
//! EmuWiz keeps the newest `keep` (three by default) automatic backups of each
//! card and never removes one the person made. Two more things hold a backup
//! whatever its kind: an Undo that can still use it (a completed change whose
//! card still holds exactly what the change put there), and a Cheat Finder
//! recovery that is still waiting for the player's decision. So does a card
//! change that did not finish (or whose journal cannot be read), and a backup
//! the card was restored from is kept as well. A held backup is
//! never removed, by EmuWiz or on request; a backup the person made is
//! removed only when they ask.

use super::backup::{BackupKind, CardBackup, SPACE_MARGIN, list_backups, record_path};
use super::restore::{self, Places};
use super::{CardError, read_card_bytes, sha256_hex};
use crate::memory_card_inventory::restore_guard::{Ps2RestorePhase, load_ps2_restore_journal};
use crate::save_snapshots::tree_restore::safety::RestoreSpaceProvider;
use std::path::{Path, PathBuf};

/// Why a backup must stay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    /// This change's Undo puts the card back from it.
    Undo(PathBuf),
    /// A Cheat Finder recovery (its record) still waits on it.
    Recovery(PathBuf),
    /// Undo of saves Keep Progress merged (its record) can still use it.
    SaveUndo(PathBuf),
    /// A card change (its journal) that did not finish, or whose journal
    /// cannot be read, may still need it.
    Unfinished(PathBuf),
    /// The card was restored from it in this change (its journal).
    RestoredFrom(PathBuf),
}

impl Hold {
    pub fn words(&self) -> &'static str {
        match self {
            Self::Undo(_) => "needed for Undo",
            Self::Recovery(_) => "a Cheat Finder recovery is waiting on it",
            Self::SaveUndo(_) => "needed to undo saves Keep Progress merged",
            Self::Unfinished(_) => "a card change that did not finish may need it",
            Self::RestoredFrom(_) => "you restored your card from it",
        }
    }

    /// What is lost when the backup is removed anyway.
    pub fn lost(&self) -> &'static str {
        match self {
            Self::Undo(_) => "Undo of a card change will no longer be possible",
            Self::Recovery(_) => {
                "saves from a Cheat Finder session still waiting for your decision can no longer \
                 be recovered"
            }
            Self::SaveUndo(_) => {
                "saves Keep Progress merged can no longer be undone, and their earlier versions \
                 are gone"
            }
            Self::Unfinished(_) => {
                "a card change that did not finish can no longer be completed or put back from it"
            }
            Self::RestoredFrom(_) => {
                "the backup your card was restored from is gone; the card itself is not changed"
            }
        }
    }
}

/// One backup, with what holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupUse {
    pub backup: CardBackup,
    pub holds: Vec<Hold>,
}

impl BackupUse {
    /// The person may delete it.
    pub fn deletable(&self) -> bool {
        self.holds.is_empty()
    }

    /// EmuWiz may remove it by itself, under the retention policy.
    pub fn automatic_and_free(&self) -> bool {
        self.holds.is_empty() && self.backup.kind == BackupKind::Automatic
    }
}

/// Every backup in `places.backups`, with its holds: the Undo of changes
/// found in `places.journals`, and `extra` (backup record, hold) from other
/// features, such as Cheat Finder recoveries. Read-only.
pub fn survey(places: &Places, extra: &[(PathBuf, Hold)]) -> Vec<BackupUse> {
    // (backup file, hold); `None` for the file: every backup, because the
    // journal does not say which it needs.
    let mut journal_holds: Vec<(Option<PathBuf>, Hold)> = Vec::new();
    for change in restore::changes(places).records {
        let Ok(journal) = load_ps2_restore_journal(&change.path) else {
            // Read as leniently as it takes; a journal that names nothing
            // holds everything.
            let named = named_in_unreadable(&change.path);
            if named.is_empty() {
                journal_holds.push((None, Hold::Unfinished(change.path.clone())));
            }
            journal_holds.extend(
                named
                    .into_iter()
                    .map(|file| (Some(file), Hold::Unfinished(change.path.clone()))),
            );
            continue;
        };
        match journal.phase {
            Ps2RestorePhase::Published => {
                // A card that cannot be read keeps it, to be safe.
                let usable = match read_card_bytes(&journal.card_path) {
                    Ok(bytes) => journal.post_sha256 == Some(sha256_hex(&bytes)),
                    Err(_) => true,
                };
                if usable {
                    journal_holds
                        .push((Some(journal.backup_path), Hold::Undo(change.path.clone())));
                }
                journal_holds.push((Some(journal.psu_path), Hold::RestoredFrom(change.path)));
            }
            // Finished, and nothing of it is left to put back.
            Ps2RestorePhase::RolledBack | Ps2RestorePhase::Abandoned | Ps2RestorePhase::Undone => {}
            _ => {
                for file in [journal.backup_path, journal.psu_path] {
                    journal_holds.push((Some(file), Hold::Unfinished(change.path.clone())));
                }
            }
        }
    }
    list_backups(&places.backups)
        .into_iter()
        .map(|backup| {
            let mut holds: Vec<Hold> = journal_holds
                .iter()
                .filter(|(file, _)| file.as_ref().is_none_or(|file| *file == backup.backup_file))
                // A recovery copy has its own life: it stays while its
                // recovery waits and goes when that ends, also when a
                // merge happened to go in through it.
                .filter(|(_, hold)| {
                    !(matches!(hold, Hold::RestoredFrom(_))
                        && backup.kind == BackupKind::RecoveryCopy)
                })
                .map(|(_, hold)| hold.clone())
                .collect();
            holds.extend(
                extra
                    .iter()
                    .filter(|(record, _)| *record == backup.record_file())
                    .map(|(_, hold)| hold.clone()),
            );
            BackupUse { backup, holds }
        })
        .collect()
}

/// The backup files a journal that does not load still names.
fn named_in_unreadable(journal: &Path) -> Vec<PathBuf> {
    // A journal has a heading line before its record.
    let Some(loose) = std::fs::read(journal).ok().and_then(|text| {
        let record = text.iter().position(|b| *b == b'{')?;
        serde_json::from_slice::<serde_json::Value>(&text[record..]).ok()
    }) else {
        return Vec::new();
    };
    ["backup_path", "psu_path"]
        .iter()
        .filter_map(|key| loose.get(key)?.as_str().map(PathBuf::from))
        .collect()
}

/// Whether the Undo of the change in `journal` can succeed now: it is done
/// and not undone, and the card holds exactly what it put there. Read-only.
pub fn undo_can_succeed(journal: &Path) -> bool {
    load_ps2_restore_journal(journal).is_ok_and(|journal| {
        journal.phase == Ps2RestorePhase::Published
            && (journal.created || journal.backup_path.is_file())
            && read_card_bytes(&journal.card_path)
                .is_ok_and(|bytes| journal.post_sha256 == Some(sha256_hex(&bytes)))
    })
}

/// Bytes all of these backups take.
pub fn total_bytes(uses: &[BackupUse]) -> u64 {
    uses.iter().map(|u| u.backup.size_bytes).sum()
}

/// Removes one backup and its record, if nothing holds it and it is a plain
/// file directly in `root`. Returns the bytes freed.
pub fn delete(root: &Path, used: &BackupUse) -> Result<u64, String> {
    if let Some(hold) = used.holds.first() {
        return Err(format!("this backup is kept: {}", hold.words()));
    }
    remove(root, used)
}

/// Removes a backup something still needs, because the person chose to
/// after being shown exactly these holds: `understood` must be the holds as
/// they are now, or nothing is removed.
pub fn delete_protected(root: &Path, used: &BackupUse, understood: &[Hold]) -> Result<u64, String> {
    if used.holds != understood {
        return Err(
            "what this backup is needed for has changed since it was shown; nothing was deleted"
                .into(),
        );
    }
    remove(root, used)
}

fn remove(root: &Path, used: &BackupUse) -> Result<u64, String> {
    let file = &used.backup.backup_file;
    let root = std::fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let parent = file.parent().and_then(|p| std::fs::canonicalize(p).ok());
    let meta = std::fs::symlink_metadata(file).map_err(|e| format!("{}: {e}", file.display()))?;
    if parent.as_deref() != Some(root.as_path()) || !meta.is_file() {
        return Err(format!("{} is not a backup EmuWiz keeps", file.display()));
    }
    let record = record_path(file);
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Out of the list first, so a backup half removed is never offered.
    let hidden = root.join(format!(".{name}.removing.json"));
    std::fs::rename(&record, &hidden).map_err(|e| format!("{}: {e}", record.display()))?;
    std::fs::remove_file(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let _ = std::fs::remove_file(&hidden);
    Ok(meta.len())
}

/// Removes the oldest automatic backups of each card beyond the newest
/// `keep` that nothing holds. Backups the person made, recovery copies and
/// held backups are never removed and do not count. Returns what was
/// removed, with the bytes freed.
pub fn prune(root: &Path, uses: &[BackupUse], keep: usize) -> Vec<(PathBuf, u64)> {
    let mut sources: Vec<&Path> = uses.iter().map(|u| u.backup.source.as_path()).collect();
    sources.sort();
    sources.dedup();
    let mut removed = Vec::new();
    for source in sources {
        let mut free: Vec<&BackupUse> = uses
            .iter()
            .filter(|u| u.backup.source == source && u.automatic_and_free())
            .collect();
        free.sort_by_key(|u| {
            std::cmp::Reverse((u.backup.created_unix_seconds, u.backup.backup_file.clone()))
        });
        for old in free.into_iter().skip(keep.max(1)) {
            if let Ok(bytes) = delete(root, old) {
                removed.push((old.backup.backup_file.clone(), bytes));
            }
        }
    }
    removed
}

/// Refuses unless the filesystem `folder` is on (or would be made on) has
/// room for `bytes` and a margin.
pub fn ensure_space(
    space: &dyn RestoreSpaceProvider,
    folder: &Path,
    bytes: u64,
) -> Result<(), CardError> {
    let there = folder
        .ancestors()
        .find(|at| at.is_dir())
        .ok_or_else(|| CardError::Io(format!("{} has no folder to look at", folder.display())))?;
    let free = space
        .available_bytes(there)
        .map_err(|e| CardError::Io(format!("free space on {}: {e}", there.display())))?;
    let needed = bytes.saturating_add(SPACE_MARGIN);
    if free < needed {
        return Err(CardError::Refused(format!(
            "there is not enough free space for a backup ({} MB free, {} MB needed); nothing \
             was written",
            free / (1024 * 1024),
            needed.div_ceil(1024 * 1024)
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
