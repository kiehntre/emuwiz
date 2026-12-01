//! EXCALIBUR W8.1: RetroArch cheat file exports and updates as History &
//! Undo shows them. No undo engine of its own: the records are the cheat
//! installer's journals ([`discover_cheat_history`]) and Undo is the
//! existing rollback ([`execute_cheat_rollback_run`], the same one as
//! `emuwiz-cli retroarch-cheat-rollback`), exact-match rule included. This
//! module only picks the Cheat Finder's records and says why one cannot be
//! undone, from what is actually in the file now.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::native_export::{self, CATALOGUE_SOURCE, describe_change, sha_hex};
use crate::patch_manager::{
    CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME, CHEAT_INSTALL_RUNS_DIRECTORY_NAME,
    CHEAT_ROLLBACK_RUNS_DIRECTORY_NAME, CheatDestinationAssessment, CheatHistoryEntry,
    CheatHistoryOptions, CheatInstallOutcome, CheatRollbackAvailability, CheatRollbackOptions,
    CheatRollbackOutcome, discover_cheat_history, execute_cheat_rollback_run,
    parse_cheat_install_run,
};

/// Whether one change can be undone now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoState {
    Available,
    AlreadyUndone,
    /// Nothing of it remains (or nothing was written).
    NothingToUndo,
    /// It stays as it is; `why` says what changed.
    Refused,
}

/// One export or update, from its install record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheatFileRecord {
    pub run_id: String,
    pub journal: PathBuf,
    /// The cheat file's own name (the game file's name).
    pub game: String,
    pub destination: PathBuf,
    /// RetroArch's cheat folder as recorded.
    pub root: PathBuf,
    pub at: u64,
    /// An update of an existing file (otherwise a new file).
    pub update: bool,
    /// What it did, in words.
    pub did: Vec<String>,
    pub state: UndoState,
    pub why: Vec<String>,
    installed_hash: Option<String>,
    observed_hash: Option<String>,
}

fn options(data_dir: &Path) -> CheatHistoryOptions {
    CheatHistoryOptions {
        journal_root: data_dir.join(CHEAT_INSTALL_RUNS_DIRECTORY_NAME),
        backup_root: data_dir.join(CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME),
        rollback_journal_root: data_dir.join(CHEAT_ROLLBACK_RUNS_DIRECTORY_NAME),
    }
}

/// A file read only when its content is the recorded one.
fn read_known(path: &Path, hash: Option<&str>) -> Option<Vec<u8>> {
    let bytes = native_export::read_cht(path).ok()?;
    (Some(sha_hex(&bytes).as_str()) == hash).then_some(bytes)
}

/// The copy of what was written, kept in EmuWiz's own export folder.
fn written(data_dir: &Path, e: &CheatHistoryEntry) -> Option<Vec<u8>> {
    let copy = Path::new(&e.source_path.display);
    if e.source_path.lossy || copy.parent()? != data_dir.join("cheat-exports/retroarch") {
        return None;
    }
    read_known(copy, e.installed_hash.as_deref())
}

/// The Cheat Finder's RetroArch exports and updates, newest first, and any
/// record that could not be read.
pub fn records(data_dir: &Path) -> (Vec<CheatFileRecord>, Vec<String>) {
    let report = discover_cheat_history(&options(data_dir));
    let warnings = report
        .warnings
        .iter()
        .map(|w| format!("{}: {}", w.path.display, w.message))
        .collect();
    let mut out: Vec<CheatFileRecord> = Vec::new();
    let mut now: Vec<Option<(Vec<u8>, Vec<u8>)>> = Vec::new();
    for j in &report.entries {
        if j.catalogue_source != CATALOGUE_SOURCE || j.dry_run {
            continue;
        }
        let (Some(e), Some(root)) = (j.entries.first(), j.destination_root.as_ref()) else {
            continue;
        };
        let Some(dest) = e.destination_path.as_ref() else {
            continue;
        };
        if root.lossy || dest.lossy || j.journal_path.lossy {
            continue;
        }
        let destination = PathBuf::from(&dest.display);
        let update = e.original_outcome == CheatInstallOutcome::ReplacedWithBackup;
        let copy = written(data_dir, e);
        let mut did = Vec::new();
        if let Some(new) = &copy {
            // `cheats = 0` stands for "no file before".
            let before = match (&e.backup_path, update) {
                (Some(b), true) if !b.lossy => {
                    read_known(Path::new(&b.display), e.previous_hash.as_deref())
                }
                (_, false) => Some(b"cheats = 0\n".to_vec()),
                _ => None,
            };
            if let Some(before) = before {
                did = describe_change(&before, new).lines;
            }
        }
        let (state, why) = match e.rollback_availability {
            CheatRollbackAvailability::Available => (UndoState::Available, Vec::new()),
            CheatRollbackAvailability::AlreadyCompleted => (UndoState::AlreadyUndone, Vec::new()),
            CheatRollbackAvailability::Unnecessary => (
                UndoState::NothingToUndo,
                vec![
                    if e.destination == CheatDestinationAssessment::Missing {
                        "The file is no longer there, so there is nothing to undo."
                    } else {
                        "Nothing of this change is in the file now."
                    }
                    .to_string(),
                ],
            ),
            CheatRollbackAvailability::BlockedDestinationChanged
                if e.destination == CheatDestinationAssessment::Missing =>
            {
                (
                    UndoState::Refused,
                    vec!["The file was removed since, so EmuWiz leaves it removed.".to_string()],
                )
            }
            CheatRollbackAvailability::BlockedDestinationChanged => {
                (UndoState::Refused, Vec::new())
            }
            _ => (UndoState::Refused, e.rollback_reasons.clone()),
        };
        // Both sides of a changed file, for the words below.
        let sides = (state == UndoState::Refused && why.is_empty())
            .then(|| {
                let current = read_known(&destination, e.destination_observed_hash.as_deref())?;
                Some((copy?, current))
            })
            .flatten();
        now.push(sides);
        out.push(CheatFileRecord {
            run_id: j.run_id.clone(),
            journal: PathBuf::from(&j.journal_path.display),
            game: destination
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            destination,
            root: PathBuf::from(&root.display),
            at: j
                .completed_at_unix_seconds
                .unwrap_or(j.started_at_unix_seconds),
            update,
            did,
            state,
            why,
            installed_hash: e.installed_hash.clone(),
            observed_hash: e.destination_observed_hash.clone(),
        });
    }
    for i in 0..out.len() {
        if out[i].state != UndoState::Refused || !out[i].why.is_empty() {
            continue;
        }
        let by_emuwiz = out.iter().enumerate().any(|(k, o)| {
            k != i
                && o.destination == out[i].destination
                && o.state == UndoState::Available
                && o.installed_hash.is_some()
                && o.installed_hash == out[i].observed_hash
        });
        out[i].why = if by_emuwiz {
            vec!["A later EmuWiz update changed this file. Undo that one first.".to_string()]
        } else {
            refusal(now[i].take())
        };
    }
    // Times are whole seconds; run ids carry the order within one.
    out.sort_by(|a, b| (b.at, &b.run_id).cmp(&(a.at, &a.run_id)));
    // Two records whose files are byte-identical both match: newest first,
    // so an Undo always goes back one step (found in the live run).
    for i in 0..out.len() {
        let newer = out[..i]
            .iter()
            .any(|o| o.state == UndoState::Available && o.destination == out[i].destination);
        if newer && out[i].state == UndoState::Available {
            out[i].state = UndoState::Refused;
            out[i].why =
                vec!["A later EmuWiz change made this file. Undo that one first.".to_string()];
        }
    }
    (out, warnings)
}

fn refusal(sides: Option<(Vec<u8>, Vec<u8>)>) -> Vec<String> {
    let Some((recorded, current)) = sides else {
        return vec![
            "The file is not the one EmuWiz wrote, so it is left exactly as it is. What changed \
             could not be worked out."
                .into(),
        ];
    };
    let change = describe_change(&recorded, &current);
    let mut why = vec![if change.retroarch_like {
        "The file is not exactly the one EmuWiz wrote. This is what RetroArch does by itself: it \
         rewrites the file when it closes and saves which cheats are on."
            .to_string()
    } else {
        "The file was changed outside EmuWiz (by hand, in RetroArch's menu or by another program)."
            .to_string()
    }];
    why.extend(change.lines);
    why.push("Undo only ever works on the exact file EmuWiz wrote, so nothing is changed.".into());
    why
}

/// Undoes one record through the existing rollback: a dry run first, then
/// the same run for real. `target_root` is RetroArch's cheat folder as found
/// now; a record for another folder is refused. Every check is the
/// engine's, made again on the file as it is at that moment. `idle` says
/// whether RetroArch is closed ([`super::running_guard::retroarch_idle`]);
/// it is asked first, again right before the change, and after it.
pub fn undo(
    data_dir: &Path,
    run_id: &str,
    target_root: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    idle(target_root)?;
    let (all, _) = records(data_dir);
    let mut found = all.into_iter().filter(|r| r.run_id == run_id);
    let record = match (found.next(), found.next()) {
        (Some(r), None) => r,
        _ => return Err("this change's record could not be found".into()),
    };
    if record.state != UndoState::Available {
        return Err(if record.why.is_empty() {
            "this change was already undone".to_string()
        } else {
            record.why.join(" ")
        });
    }
    if record.root != target_root {
        return Err(format!(
            "this change was made in {}, but RetroArch's cheat folder is now {}",
            record.root.display(),
            target_root.display()
        ));
    }
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let run = |dry_run: bool| {
        execute_cheat_rollback_run(
            &record.journal,
            &CheatRollbackOptions {
                journal_path: record.journal.clone(),
                destination_root: target_root.to_path_buf(),
                backup_directory: data_dir.join(CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME),
                rollback_journal_directory: data_dir.join(CHEAT_ROLLBACK_RUNS_DIRECTORY_NAME),
                dry_run,
                confirmed: !dry_run,
                run_id: format!("cheat-rollback-{:x}-{}", now.as_nanos(), std::process::id()),
                started_at_unix_seconds: now.as_secs(),
            },
        )
    };
    let failed = |o: CheatRollbackOutcome, message: &str| {
        if o == CheatRollbackOutcome::FailedDestinationChanged {
            // It changed after the page was read: say what changed.
            let again = records(data_dir).0;
            again
                .into_iter()
                .find(|r| r.run_id == run_id)
                .filter(|r| !r.why.is_empty())
                .map_or_else(
                    || "the file changed, so nothing was undone".to_string(),
                    |r| r.why.join(" "),
                )
        } else {
            format!("nothing was undone ({o:?}: {message})")
        }
    };
    let dry = run(true);
    match dry.run.entries.as_slice() {
        [e] if matches!(
            e.outcome,
            CheatRollbackOutcome::WouldRemoveInstalledFile
                | CheatRollbackOutcome::WouldRestoreBackup
        ) => {}
        [e] => return Err(failed(e.outcome, &e.message)),
        _ => return Err("the record does not describe exactly one file".into()),
    }
    idle(target_root)?;
    let done = run(false);
    let entry = done
        .run
        .entries
        .first()
        .ok_or("the rollback reported nothing")?;
    let said = match entry.outcome {
        CheatRollbackOutcome::RemovedInstalledFile => format!(
            "Undone: {} was removed. There was no file before it.",
            record.destination.display()
        ),
        CheatRollbackOutcome::RestoredBackup => format!(
            "Undone: {} is exactly the file it was before the update.",
            record.destination.display()
        ),
        CheatRollbackOutcome::AlreadyRestored => "It was already undone.".to_string(),
        other => return Err(failed(other, &entry.message)),
    };
    let said = match idle(target_root) {
        Ok(()) => said,
        Err(_) => format!(
            "{said} But RetroArch was started meanwhile and may write its own version back when \
             it closes; check the file then."
        ),
    };
    match done.journal_error {
        None => Ok(said),
        Some(e) => Ok(format!("{said} But its record could not be completed: {e}")),
    }
}

/// For the CLI rollback: `Err` when `journal` is a Cheat Finder record and
/// RetroArch is running. Other journals keep their own rules.
pub fn check_cli_rollback(journal: &Path, cheat_root: &Path) -> Result<(), String> {
    cli_rollback(journal, cheat_root, &super::running_guard::retroarch_idle)
}

fn cli_rollback(
    journal: &Path,
    cheat_root: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let ours = std::fs::read_to_string(journal)
        .ok()
        .and_then(|t| parse_cheat_install_run(&t).ok())
        .is_some_and(|run| run.catalogue_source == CATALOGUE_SOURCE);
    if ours { idle(cheat_root) } else { Ok(()) }
}

#[cfg(test)]
mod tests;
