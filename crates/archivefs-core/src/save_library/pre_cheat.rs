//! Pre-cheat protection: before a game is played with cheats on, its live
//! saves are kept as ordinary save snapshots, so the Saves page lists them and
//! restores them with its reviewed guard, receipt and Undo.
//!
//! Nothing here writes a live save except [`restore`] and [`undo`], which are
//! the reviewed single-file guard unchanged. Nothing is ever restored
//! automatically: progress made while playing, with or without cheats, stays
//! saved until the person chooses to go back.
//!
//! A pre-cheat snapshot is marked by its snapshot id (`pre-cheat-<unix>-<n>`),
//! which is also its folder name, so no record format changes and older
//! EmuWiz versions still list it as a snapshot.

use crate::persistent_state_inventory::StateEmulator;
use crate::save_library::storage::{Guard, Storage};
use crate::save_snapshots::history::{
    SnapshotFreshness, SnapshotHistoryEntry, SnapshotIntegrity, create_snapshot_observed,
    history_for_location, list_snapshots, nearest_existing_directory, restore_quiescence,
};
use crate::save_snapshots::single_file_guard::{
    GuardedRestore, GuardedUndo, restore_single_file_guarded, undo_single_file_guarded,
};
use crate::save_snapshots::tree_restore::safety::{
    FilesystemSpace, QuiescenceProvider, RestoreSpaceProvider,
};
use crate::save_snapshots::{
    EmulatorUseStatus, SaveLocation, SaveRestoreApplyOptions, SaveRestoreError,
    SaveRestorePreflight, SaveRestoreReceipt, SaveSnapshot, SaveSnapshotError, SaveSnapshotRequest,
    SaveTargetBinding, build_single_file_restore_preflight, default_single_file_restore_roots,
};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const PREFIX: &str = "pre-cheat-";

/// What [`protect`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Protection {
    /// There is no save at this place yet, so there is nothing to lose.
    NothingToProtect,
    /// The newest pre-cheat snapshot already holds exactly this save.
    Reused(SaveSnapshot),
    /// A new snapshot was made and verified.
    Made(SaveSnapshot),
}

impl Protection {
    pub fn snapshot(&self) -> Option<&SaveSnapshot> {
        match self {
            Self::NothingToProtect => None,
            Self::Reused(snapshot) | Self::Made(snapshot) => Some(snapshot),
        }
    }
}

/// A snapshot made by [`protect`].
pub fn is_pre_cheat(snapshot: &SaveSnapshot) -> bool {
    snapshot.manifest.snapshot_id.starts_with(PREFIX)
}

/// Keeps the save at `location` before cheats are switched on. Storage that is
/// remote or not whole is refused before anything is read. An unchanged save
/// is not copied again. The emulator must be proved closed, as for every
/// snapshot; if it cannot be, nothing is made and the reason is returned.
pub fn protect(
    emulator: StateEmulator,
    location: &SaveLocation,
    game_identity: &str,
    platform: Option<String>,
    root: &Path,
    guard: &Guard,
    observer: &dyn QuiescenceProvider,
) -> Result<Protection, String> {
    // Decided from the mount table before the save itself is touched.
    let place = guard.place(&location.path);
    if place.absent && !place.through_link && place.storage != Storage::Remote {
        return Ok(Protection::NothingToProtect);
    }
    guard.require_whole(&location.path)?;
    guard.require_local_destination(root)?;
    if let Some(newest) = newest_entry(root, location, game_identity)
        && newest.freshness == SnapshotFreshness::MatchesCurrentSave
    {
        return Ok(Protection::Reused(newest.snapshot));
    }
    let available_space_bytes =
        nearest_existing_directory(root).and_then(|dir| FilesystemSpace.available_bytes(&dir).ok());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    // A second protection in the same second gets the next number.
    for n in 0..100u32 {
        let request = SaveSnapshotRequest {
            location: location.clone(),
            game_identity: Some(game_identity.to_string()),
            platform: platform.clone(),
            storage_root: root.to_path_buf(),
            available_space_bytes,
            snapshot_id: Some(format!("{PREFIX}{now}-{n}")),
            now_unix_seconds: Some(now),
            // Decided by the observer, under a kernel lease where possible.
            emulator_use: EmulatorUseStatus::Unknown,
        };
        match create_snapshot_observed(emulator, request, observer) {
            Ok(snapshot) => {
                crate::save_snapshots::verify_snapshot(&snapshot)
                    .map_err(|error| format!("the new snapshot did not verify: {error}"))?;
                return Ok(Protection::Made(snapshot));
            }
            Err(SaveSnapshotError::InvalidPath { detail, .. })
                if detail == "snapshot id already exists" => {}
            Err(error) => return Err(explain(&error)),
        }
    }
    Err("too many snapshots were made for this save in one second".into())
}

/// The newest pre-cheat snapshot of exactly this save that still verifies.
pub fn newest(
    root: &Path,
    location: &SaveLocation,
    game_identity: &str,
) -> Option<SnapshotHistoryEntry> {
    newest_entry(root, location, game_identity)
}

fn newest_entry(
    root: &Path,
    location: &SaveLocation,
    game_identity: &str,
) -> Option<SnapshotHistoryEntry> {
    let listing = list_snapshots(root);
    history_for_location(&listing, location, game_identity)
        .into_iter()
        .find(|entry| {
            is_pre_cheat(&entry.snapshot) && entry.integrity == SnapshotIntegrity::Verified
        })
}

/// The preview a restore of `entry` needs, observed now.
pub fn preview(
    entry: &SnapshotHistoryEntry,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
) -> SaveRestorePreflight {
    let binding = SaveTargetBinding::from_snapshot(&entry.snapshot);
    let quiescence = restore_quiescence(emulator, &binding.target_path, observer);
    build_single_file_restore_preflight(&entry.snapshot, &binding, quiescence)
}

/// Why a restore of `entry` would be refused now, in words; `None` when it
/// may be offered. The same checks run again when it is done.
pub fn restore_refusal(
    entry: &SnapshotHistoryEntry,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
) -> Option<String> {
    preview(entry, emulator, observer)
        .refusals
        .first()
        .map(ToString::to_string)
}

/// Puts the save back as it was in `entry`, after the person confirmed
/// `confirmed`: the current save is snapshotted and verified first, the write
/// is atomic and read back, and a receipt makes it undoable.
pub fn restore(
    entry: &SnapshotHistoryEntry,
    confirmed: &SaveRestorePreflight,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    options: &SaveRestoreApplyOptions,
) -> Result<GuardedRestore, SaveRestoreError> {
    restore_single_file_guarded(&entry.snapshot, confirmed, emulator, observer, options)
}

/// Where the Saves page keeps restore backups and receipts, so a pre-cheat
/// restore is listed and undone there like any other.
pub fn restore_options() -> Result<SaveRestoreApplyOptions, String> {
    let (backup_root, receipt_root) =
        default_single_file_restore_roots().map_err(|error| error.to_string())?;
    Ok(SaveRestoreApplyOptions {
        backup_root,
        receipt_root,
        now_unix_seconds: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
    })
}

/// Takes back a [`restore`] while the save has not changed since.
pub fn undo(
    receipt: &SaveRestoreReceipt,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
) -> Result<GuardedUndo, SaveRestoreError> {
    undo_single_file_guarded(receipt, emulator, observer)
}

fn explain(error: &SaveSnapshotError) -> String {
    match error {
        SaveSnapshotError::EmulatorRunning => {
            "the emulator is running; close it so the save can be kept first".into()
        }
        SaveSnapshotError::CardInUse => {
            "another program has the save open; close it so the save can be kept first".into()
        }
        SaveSnapshotError::EmulatorUseUnknown => {
            "EmuWiz cannot prove the emulator is closed, so the save cannot be kept first".into()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests;
