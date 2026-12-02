//! RetroArch playlists follow a game EmuWiz renamed or moved, and follow it
//! back when that is undone. The rewriting itself is
//! [`crate::retroarch_playlist_relink`] (JSON playlists only, a kept backup
//! beside each file, an atomic replace, nothing while RetroArch runs); this
//! module only decides which paths changed.
//!
//! A playlist is never part of the game's change: a playlist that cannot be
//! updated is reported, and never stops, rolls back or blocks the game's own
//! rename, move or Undo.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::dat::rename_apply::model::{EntryState, RenameTransaction};

/// Old path to new path for every entry this transaction moved.
pub fn applied_moves(transaction: &RenameTransaction) -> BTreeMap<PathBuf, PathBuf> {
    transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::Applied)
        .filter(|entry| entry.source_path != entry.destination_path)
        .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
        .collect()
}

/// New path to old path for every entry an Undo put back: applied before the
/// Undo, rolled back by it (the rollback engine checked the file is the one
/// that was moved), back at its old path and gone from the new one. Only
/// playlist items at exactly those new paths are pointed back, so an item
/// added or changed elsewhere is never clobbered.
pub fn undone_moves(
    before: &RenameTransaction,
    after: &RenameTransaction,
) -> BTreeMap<PathBuf, PathBuf> {
    let applied: BTreeMap<(&Path, &Path), ()> = before
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::Applied)
        .map(|entry| {
            (
                (
                    entry.source_path.as_path(),
                    entry.destination_path.as_path(),
                ),
                (),
            )
        })
        .collect();
    after
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::RolledBack)
        .filter(|entry| entry.source_path != entry.destination_path)
        .filter(|entry| {
            applied.contains_key(&(
                entry.source_path.as_path(),
                entry.destination_path.as_path(),
            ))
        })
        .filter(|entry| is_back(&entry.destination_path, &entry.source_path))
        .map(|entry| (entry.destination_path.clone(), entry.source_path.clone()))
        .collect()
}

/// The thing at `new` is gone and something is at `old` again.
pub fn is_back(new: &Path, old: &Path) -> bool {
    std::fs::symlink_metadata(new).is_err() && std::fs::symlink_metadata(old).is_ok()
}

/// Follows `moves` in the RetroArch playlists under `home` (native and
/// Flatpak installs) and returns the outcome line. `home` is `None` in tests,
/// which never reach the person's own playlists.
pub fn follow_in_home(home: Option<&Path>, moves: &BTreeMap<PathBuf, PathBuf>) -> Option<String> {
    let home = home?;
    if moves.is_empty() {
        return None;
    }
    let dirs = crate::retroarch_playlist_relink::playlist_dirs(home);
    summary_line(&crate::retroarch_playlist_relink::relink_playlists(
        &dirs, moves,
    ))
}

/// The person's home folder for [`follow_in_home`]; `None` when unknown.
pub fn home_folder() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// One line for an outcome message, or `None` when no playlist was involved.
pub fn summary_line(report: &crate::retroarch_playlist_relink::RelinkReport) -> Option<String> {
    if report.retroarch_running {
        return Some(
            "RetroArch is open, so its playlists were not updated: they still list the previous file name."
                .into(),
        );
    }
    let mut parts = Vec::new();
    if report.items > 0 {
        parts.push(format!(
            "{} RetroArch playlist entr{} updated in {} playlist{} (a backup of each is kept beside it)",
            report.items,
            if report.items == 1 { "y" } else { "ies" },
            report.rewritten.len(),
            if report.rewritten.len() == 1 { "" } else { "s" },
        ));
    }
    if !report.skipped.is_empty() {
        parts.push(format!(
            "{} RetroArch playlist{} not updated: {}",
            report.skipped.len(),
            if report.skipped.len() == 1 { "" } else { "s" },
            report
                .skipped
                .iter()
                .map(|(file, why)| format!("{} ({why})", file.display()))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    (!parts.is_empty()).then(|| format!("{}.", parts.join(". ")))
}

// Tested end to end with real renames in `game_rename_tests.rs`.
