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

use crate::persistent_state_inventory::{
    PersistentStateInventory, PersistentStateRecord, PersistentStateRoot, StateEmulator,
    StateInstallation, StatePathOrigin,
};
use crate::save_library::storage::{Guard, Storage};
use crate::save_snapshots::history::{
    SnapshotFreshness, SnapshotHistoryEntry, create_snapshot_observed, history_for_location,
    list_snapshots, nearest_existing_directory, restore_quiescence,
};
use crate::save_snapshots::single_file_guard::{
    GuardedRestore, GuardedUndo, restore_single_file_guarded, undo_single_file_guarded,
};
use crate::save_snapshots::tree_restore::safety::{
    FilesystemSpace, QuiescenceProvider, RestoreSpaceProvider,
};
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveRestoreApplyOptions,
    SaveRestoreError, SaveRestorePreflight, SaveRestoreReceipt, SaveSnapshot, SaveSnapshotError,
    SaveSnapshotRequest, SaveTargetBinding, build_single_file_restore_preflight,
    default_single_file_restore_roots,
};
use std::path::{Path, PathBuf};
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

/// Where a live save is, as the Saves page names it: the emulator, and the
/// profile it belongs to (the selected installation, else the slot's
/// profile). A snapshot made with another name for the same file is shown as
/// "different emulator setup" and is not restored, so callers use this.
pub fn location_for(
    record: &PersistentStateRecord,
    artifact_type: SaveArtifactType,
) -> SaveLocation {
    SaveLocation {
        path: record.path.clone(),
        emulator: Some(record.emulator.as_str().to_string()),
        profile: record
            .selected_installation
            .as_ref()
            .map(|installation| installation.installation_id.clone())
            .or_else(|| record.slot_profile_account.clone()),
        artifact_type,
        provenance: match record.source_path_origin {
            StatePathOrigin::Configured | StatePathOrigin::ExplicitCustom => {
                SaveProvenance::ConfiguredPath
            }
            StatePathOrigin::Native | StatePathOrigin::Flatpak | StatePathOrigin::Portable => {
                SaveProvenance::EmulatorProfile
            }
        },
    }
}

/// The emulator save folders EmuWiz remembers, as the Saves page lists them:
/// one root per remembered emulator profile, keyed by that profile's id.
pub fn remembered_state_roots() -> Vec<PersistentStateRoot> {
    crate::patch_manager::load_remembered_emulator_profiles_default()
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|profile| {
            let emulator = match profile.adapter.as_str() {
                "retroarch" => StateEmulator::RetroArch,
                "duckstation" => StateEmulator::DuckStation,
                "pcsx2" => StateEmulator::Pcsx2,
                "rpcs3" => StateEmulator::Rpcs3,
                "ppsspp" => StateEmulator::Ppsspp,
                "dolphin" => StateEmulator::Dolphin,
                "flycast" => StateEmulator::Flycast,
                "mame" => StateEmulator::Mame,
                "hatari" => StateEmulator::Hatari,
                "fs-uae" | "fsuae" => StateEmulator::FsUae,
                "xemu" => StateEmulator::Xemu,
                "xenia" => StateEmulator::Xenia,
                "cemu" => StateEmulator::Cemu,
                "vita3k" => StateEmulator::Vita3k,
                _ => StateEmulator::Unknown,
            };
            (emulator != StateEmulator::Unknown).then(|| {
                let mut root = PersistentStateRoot::configured(emulator, profile.root, None);
                root.installation = Some(StateInstallation {
                    installation_id: profile.profile_id,
                    executable: None,
                    version: None,
                    profile: None,
                    firmware_context: None,
                    selected: true,
                });
                root
            })
        })
        .collect()
}

/// The Saves page's location for the save file at `path`, found through the
/// same remembered roots and SRAM-origin inventory the page uses. Refused when
/// no record or more than one is that file, or the record has warnings.
///
/// Save states are not listed by the Saves page (every state carries the
/// inventory's version warning, and numbered `.stateN` files are not
/// inventoried), so a state is named by the remembered root that contains it.
pub fn location_for_path(
    emulator: StateEmulator,
    path: &Path,
    artifact_type: SaveArtifactType,
) -> Result<SaveLocation, String> {
    let roots = remembered_state_roots();
    if artifact_type == SaveArtifactType::SaveState {
        return Ok(state_location(&roots, emulator, path));
    }
    let inventory = crate::sram_provenance::inventory_with_sram_origins(&roots);
    location_among(&inventory, emulator, path, artifact_type)
}

/// The end of the refusal for a file that no save folder EmuWiz knows lists.
pub const NOT_LISTED: &str = " is not in a save folder EmuWiz knows, so it cannot be kept first";

fn location_among(
    inventory: &PersistentStateInventory,
    emulator: StateEmulator,
    path: &Path,
    artifact_type: SaveArtifactType,
) -> Result<SaveLocation, String> {
    let same: Vec<_> = inventory
        .records
        .iter()
        .filter(|record| record.emulator == emulator && record.path == path)
        .collect();
    match same.as_slice() {
        [] => Err(format!("{}{NOT_LISTED}", path.display())),
        [record] if !record.warnings.is_empty() => Err(format!(
            "{} cannot be kept first: {}",
            path.display(),
            record.warnings.join("; ")
        )),
        [record] => Ok(location_for(record, artifact_type)),
        _ => Err(format!(
            "{} is listed under more than one emulator profile, so EmuWiz cannot tell which it belongs to",
            path.display()
        )),
    }
}

/// A save state's location: the innermost remembered root of this emulator
/// that contains it gives the profile.
fn state_location(
    roots: &[PersistentStateRoot],
    emulator: StateEmulator,
    path: &Path,
) -> SaveLocation {
    let root = roots
        .iter()
        .filter(|root| root.emulator == emulator && path.starts_with(&root.path))
        .max_by_key(|root| root.path.components().count());
    SaveLocation {
        path: path.to_path_buf(),
        emulator: Some(emulator.as_str().to_string()),
        profile: root
            .and_then(|root| root.installation.as_ref())
            .map(|installation| installation.installation_id.clone()),
        artifact_type: SaveArtifactType::SaveState,
        provenance: if root.is_some() {
            SaveProvenance::ConfiguredPath
        } else {
            SaveProvenance::EmulatorProfile
        },
    }
}

/// A snapshot made by [`protect`].
pub fn is_pre_cheat(snapshot: &SaveSnapshot) -> bool {
    snapshot.manifest.snapshot_id.starts_with(PREFIX)
}

/// The RetroArch save backups taken before cheats for the game with this
/// verified loose-ROM key, newest first, each verified against its own
/// manifest. They are found by the game recorded when each was taken (while
/// the save was this game's), never by the save file as it is now, so they
/// stay listed after the cheat run changed it, and a save kept beside the
/// game is listed too.
/// The one game key pre-cheat backups are kept and listed under: the
/// SHA-256 of the exact plain file Play with cheats launches. The same for a
/// verified cartridge, a disc's launch file and an owner-approved unverified
/// game, so a backup made at launch is always listed for its game. Reads the
/// whole file.
pub fn game_key_of_content(content: &Path) -> Result<String, String> {
    Ok(crate::cheat_finder::cheat_store::GameKey::of_file(content)?
        .sha_hex()
        .to_ascii_lowercase())
}

/// [`backups_for_game`] for the game launched from `content`. The file is
/// read only when there is any backup taken before cheats to match, and its
/// key is remembered while its size and modification time are unchanged.
pub fn backups_for_content(root: &Path, content: &Path) -> Vec<SaveSnapshot> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Seen = (PathBuf, u64, Option<SystemTime>);
    static KEYS: OnceLock<Mutex<HashMap<Seen, String>>> = OnceLock::new();
    if !list_snapshots(root).snapshots.iter().any(is_pre_cheat) {
        return Vec::new();
    }
    let Ok(metadata) = std::fs::metadata(content) else {
        return Vec::new();
    };
    if !metadata.is_file() {
        return Vec::new();
    }
    let seen = (
        content.to_path_buf(),
        metadata.len(),
        metadata.modified().ok(),
    );
    let keys = KEYS.get_or_init(Default::default);
    let known = keys.lock().ok().and_then(|k| k.get(&seen).cloned());
    let key = match known {
        Some(key) => key,
        None => match game_key_of_content(content) {
            Ok(key) => {
                if let Ok(mut k) = keys.lock() {
                    k.insert(seen, key.clone());
                }
                key
            }
            Err(_) => return Vec::new(),
        },
    };
    backups_for_game(root, &key)
}

pub fn backups_for_game(root: &Path, game_key: &str) -> Vec<SaveSnapshot> {
    let identity = format!("LooseRomSha256:{}", game_key.to_ascii_lowercase());
    let mut found: Vec<SaveSnapshot> = list_snapshots(root)
        .snapshots
        .into_iter()
        .filter(|snapshot| {
            let manifest = &snapshot.manifest;
            is_pre_cheat(snapshot)
                && manifest.artifact_type == SaveArtifactType::Sram
                && manifest.emulator.as_deref() == Some(StateEmulator::RetroArch.as_str())
                && manifest
                    .game_identity
                    .as_deref()
                    .is_some_and(|g| g.eq_ignore_ascii_case(&identity))
                && crate::save_snapshots::verify_snapshot(snapshot).is_ok()
        })
        .collect();
    found.sort_by(|a, b| {
        b.manifest
            .snapshot_unix_seconds
            .cmp(&a.manifest.snapshot_unix_seconds)
    });
    found
}

/// Where a backup goes back to: exactly the place it was kept from.
pub fn backup_location(snapshot: &SaveSnapshot) -> SaveLocation {
    let manifest = &snapshot.manifest;
    SaveLocation {
        path: manifest.original_save_path.clone(),
        emulator: manifest.emulator.clone(),
        profile: manifest.emulator_profile.clone(),
        artifact_type: manifest.artifact_type,
        provenance: manifest.provenance,
    }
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
        // Only the copy is skipped: the emulator must be proved closed now,
        // exactly as for a new copy, or Play with cheats could start while
        // another RetroArch can still write this save.
        match crate::save_snapshots::history::snapshot_emulator_use(
            emulator,
            &location.path,
            observer,
        ) {
            EmulatorUseStatus::NotDetected => {}
            EmulatorUseStatus::Running => return Err(explain(&SaveSnapshotError::EmulatorRunning)),
            EmulatorUseStatus::CardInUse => return Err(explain(&SaveSnapshotError::CardInUse)),
            EmulatorUseStatus::Unknown => {
                return Err(explain(&SaveSnapshotError::EmulatorUseUnknown));
            }
        }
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

/// The newest pre-cheat snapshot of exactly this save that still verifies and
/// was made for the same emulator and profile.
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
        // Verified, and made for this same emulator and profile: one the Saves
        // page would offer to restore. An older profile's snapshot of the
        // same file is never reused or offered.
        .find(|entry| is_pre_cheat(&entry.snapshot) && entry.compatible())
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
