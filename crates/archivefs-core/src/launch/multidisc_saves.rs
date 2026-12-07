//! Saves a multi-disc game left under another name than its playlist's
//! (#774): RetroArch names a game's battery save after what it was started
//! with, so a set launched disc by disc (EmuWiz's restart defect) saved under
//! "<Disc 1>.srm", and playlists named under earlier rules saved under those
//! names. Before such a game starts from its playlist, EmuWiz finds those
//! saves and offers to carry one over to the playlist's save name.
//!
//! Nothing here chooses: the person picks. A save found is only read; the
//! carry-over goes through the single-file restore engine (snapshot of the
//! chosen file, verified backup of anything at the playlist name, journal,
//! atomic publish, post-write verification, receipt for Undo on the Saves
//! page). The originals stay exactly where and as they were.

use super::multidisc_launch::MultiDiscPlaylist;
use crate::persistent_state_inventory::StateEmulator;
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveRestoreApplyOptions,
    SaveRestoreReceipt, SaveSnapshotRequest, SaveTargetBinding,
    build_single_file_restore_preflight, create_snapshot_of_file_for,
    history::restore_quiescence_creating, single_file_guard::restore_single_file_guarded,
    tree_restore::safety::QuiescenceProvider,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Largest battery save looked at; larger files are not SRAM.
const MAX_SAVE_BYTES: u64 = 16 * 1024 * 1024;

/// One save file found for the game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundSave {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified_unix_seconds: Option<u64>,
    pub sha256: String,
    /// What it is, for the person: "Disc 1 save", "earlier playlist save".
    pub label: String,
}

/// What Play found before starting a multi-disc game from its playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscSaveCheck {
    /// The save RetroArch will use for the playlist.
    pub target: PathBuf,
    /// What is at `target` now, if anything.
    pub current: Option<FoundSave>,
    /// Saves under other names that differ from `current` (and from each
    /// other) and were not answered before. Empty: nothing to ask.
    pub offered: Vec<FoundSave>,
}

impl DiscSaveCheck {
    pub fn asks(&self) -> bool {
        !self.offered.is_empty()
    }
}

/// Finds this game's saves in `folder` (the core's battery-save folder):
/// one per disc under the disc's own name, and the saves under the names its
/// playlist had before. Only saves that differ from the playlist save are
/// offered. Reads only; a save answered before (see [`record_answer`]) is not
/// offered again.
pub fn check_playlist_saves(
    folder: &Path,
    playlist: &MultiDiscPlaylist,
    answers: &Path,
) -> DiscSaveCheck {
    check_disc_saves(
        folder,
        &playlist.playlist_path,
        &playlist.discs,
        &playlist.earlier_names,
        answers,
    )
}

/// [`check_playlist_saves`], also offering saves under the names of the
/// player's stored confirmations of exactly these discs: a set confirmed by
/// the player and later covered by a catalogue set keeps its earlier save
/// (review of #774, R2). An unavailable store adds nothing. Reads files:
/// call from a worker.
pub fn check_playlist_saves_with_confirmations(
    folder: &Path,
    playlist: &MultiDiscPlaylist,
    answers: &Path,
    confirmations: &crate::media_set::player_confirmed::PlayerConfirmedStore,
) -> DiscSaveCheck {
    let mut earlier = playlist.earlier_names.clone();
    if let Ok(orders) = confirmations.load() {
        let current = playlist
            .playlist_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned());
        for name in confirmed_earlier_names(&orders, &playlist.discs) {
            if Some(&name) != current.as_ref() && !earlier.contains(&name) {
                earlier.push(name);
            }
        }
    }
    check_disc_saves(
        folder,
        &playlist.playlist_path,
        &playlist.discs,
        &earlier,
        answers,
    )
}

/// The earlier playlist names of every confirmation in `orders` whose discs
/// are exactly `discs` (any order).
pub fn confirmed_earlier_names(
    orders: &[crate::media_set::player_confirmed::PlayerConfirmedOrder],
    discs: &[PathBuf],
) -> Vec<String> {
    let mut names = Vec::new();
    for order in orders {
        let paths: Vec<PathBuf> = order.discs.iter().map(|disc| disc.path.clone()).collect();
        if paths.len() != discs.len() || !paths.iter().all(|path| discs.contains(path)) {
            continue;
        }
        for name in super::media_handoff::player_confirmed_names(&order.key(), &paths) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// [`check_playlist_saves`] from the playlist's parts.
pub fn check_disc_saves(
    folder: &Path,
    playlist_path: &Path,
    discs: &[PathBuf],
    earlier_names: &[String],
    answers: &Path,
) -> DiscSaveCheck {
    let stem = playlist_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let target = folder.join(format!("{stem}.srm"));
    let current = read_save(&target, "playlist save");
    let mut names: Vec<(String, String)> = discs
        .iter()
        .enumerate()
        .filter_map(|(index, disc)| {
            disc.file_stem().map(|s| {
                (
                    s.to_string_lossy().into_owned(),
                    format!("Disc {} save", index + 1),
                )
            })
        })
        .collect();
    // Also when the playlist name already has a save: RetroArch makes an
    // empty one at the first start under the new name ("Not now"), which
    // must not hide the progress kept under an earlier name. A save equal
    // to the current one is never offered.
    names.extend(
        earlier_names
            .iter()
            .map(|name| (name.clone(), "earlier playlist save".to_string())),
    );
    let answered = answered(answers, &target);
    let mut seen: BTreeSet<String> = current.iter().map(|c| c.sha256.clone()).collect();
    let mut offered = Vec::new();
    for (name, label) in names {
        if name == stem || name.contains('/') {
            continue;
        }
        let Some(found) = read_save(&folder.join(format!("{name}.srm")), &label) else {
            continue;
        };
        if answered.contains(&found.sha256) || !seen.insert(found.sha256.clone()) {
            continue;
        }
        offered.push(found);
    }
    DiscSaveCheck {
        target,
        current,
        offered,
    }
}

fn read_save(path: &Path, label: &str) -> Option<FoundSave> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_SAVE_BYTES {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Some(FoundSave {
        path: path.to_path_buf(),
        size_bytes: metadata.len(),
        modified_unix_seconds: metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_secs()),
        sha256: hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        label: label.to_string(),
    })
}

/// The person's answers, kept so the same saves are not asked about at every
/// Play: per playlist save, the contents (SHA-256) already decided on.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Answers {
    decided: Vec<(PathBuf, String)>,
}

fn answered(answers: &Path, target: &Path) -> BTreeSet<String> {
    fs::read(answers)
        .ok()
        .filter(|bytes| bytes.len() <= 1024 * 1024)
        .and_then(|bytes| serde_json::from_slice::<Answers>(&bytes).ok())
        .unwrap_or_default()
        .decided
        .into_iter()
        .filter(|(path, _)| path == target)
        .map(|(_, sha)| sha)
        .collect()
}

/// Remembers that the person decided about every save `check` offered (kept
/// what was there, or carried one over), so Play asks no more about them.
/// The save that was at the playlist name is part of the decision too: a
/// disc save identical to it was not shown separately, and must not be
/// asked about once a carry-over replaced it (seen in acceptance
/// 2026-12-06). "Not now" records nothing. Written beside, then renamed over.
pub fn record_answer(answers: &Path, check: &DiscSaveCheck) -> Result<(), String> {
    let mut all = fs::read(answers)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Answers>(&bytes).ok())
        .unwrap_or_default();
    for save in check.offered.iter().chain(check.current.iter()) {
        let entry = (check.target.clone(), save.sha256.clone());
        if !all.decided.contains(&entry) {
            all.decided.push(entry);
        }
    }
    let bytes = serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?;
    if let Some(parent) = answers.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let staged = answers.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&staged, bytes).map_err(|e| e.to_string())?;
    fs::rename(&staged, answers).map_err(|e| {
        let _ = fs::remove_file(&staged);
        e.to_string()
    })
}

/// Where the answers are kept.
pub fn default_answers_path() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("multidisc-save-answers.json"))
}

/// Where carry-over copies, backups and receipts go.
#[derive(Debug, Clone)]
pub struct CarryRoots {
    pub snapshots: PathBuf,
    pub backups: PathBuf,
    pub receipts: PathBuf,
}

impl CarryRoots {
    pub fn default_roots() -> crate::Result<Self> {
        let (backups, receipts) = crate::save_snapshots::default_single_file_restore_roots()?;
        Ok(Self {
            snapshots: crate::save_snapshots::default_snapshot_root()?,
            backups,
            receipts,
        })
    }
}

/// Carries `chosen` (only read) over to `check.target` through the
/// single-file restore engine, and checks the result is exactly the chosen
/// save. RetroArch must be closed (proved by `observer`). Returns the receipt
/// that Undo on the Saves page uses.
pub fn carry_over(
    check: &DiscSaveCheck,
    chosen: &FoundSave,
    roots: &CarryRoots,
    game_identity: &str,
    observer: &dyn QuiescenceProvider,
    now_unix_seconds: u64,
) -> Result<SaveRestoreReceipt, String> {
    if !check.offered.iter().any(|save| save == chosen) {
        return Err("That save is not one EmuWiz offered for this game.".into());
    }
    let still = read_save(&chosen.path, &chosen.label)
        .ok_or("The chosen save can no longer be read. Nothing was changed.")?;
    if still.sha256 != chosen.sha256 {
        return Err("The chosen save changed since it was shown. Nothing was changed.".into());
    }
    let request = SaveSnapshotRequest {
        location: SaveLocation {
            path: check.target.clone(),
            emulator: Some("retroarch".into()),
            profile: None,
            artifact_type: SaveArtifactType::Sram,
            provenance: SaveProvenance::EmulatorProfile,
        },
        game_identity: Some(game_identity.to_string()),
        platform: None,
        storage_root: roots.snapshots.clone(),
        available_space_bytes: None,
        snapshot_id: Some(format!(
            "carried-{now_unix_seconds}-{}",
            &chosen.sha256[..12.min(chosen.sha256.len())]
        )),
        now_unix_seconds: Some(now_unix_seconds),
        emulator_use: EmulatorUseStatus::NotDetected,
    };
    let snapshot = create_snapshot_of_file_for(&chosen.path, &request)
        .map_err(|error| format!("The save could not be copied. ({error}) Nothing was changed."))?;
    if snapshot
        .manifest
        .artifacts
        .first()
        .map(|a| a.sha256.as_str())
        != Some(&chosen.sha256)
    {
        return Err("The copy does not match the chosen save. Nothing was changed.".into());
    }
    let binding = SaveTargetBinding::from_snapshot(&snapshot);
    let quiescence = restore_quiescence_creating(StateEmulator::RetroArch, &check.target, observer);
    let preflight = build_single_file_restore_preflight(&snapshot, &binding, quiescence);
    if !preflight.ready() {
        return Err(format!(
            "The save was not carried over: {}. Nothing was changed.",
            preflight
                .refusals
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    // The player chose while looking at `check.current`. The restore guard
    // protects the target from here on; this refuses a playlist save that was
    // written, changed or removed while the question was open.
    let shown = check.current.as_ref().map(|save| save.sha256.as_str());
    let present = fs::symlink_metadata(&check.target).is_ok();
    let now = read_save(&check.target, "playlist save");
    if now.as_ref().map(|save| save.sha256.as_str()) != shown || (shown.is_none() && present) {
        return Err(
            "The playlist save changed since the question was shown. Nothing was changed; \
             press Play again to choose."
                .into(),
        );
    }
    let options = SaveRestoreApplyOptions {
        backup_root: roots.backups.clone(),
        receipt_root: roots.receipts.clone(),
        now_unix_seconds,
    };
    let done = restore_single_file_guarded(
        &snapshot,
        &preflight,
        StateEmulator::RetroArch,
        observer,
        &options,
    )
    .map_err(|error| format!("The save was not carried over. {error}"))?;
    let receipt = done.result.receipt;
    let now = read_save(&check.target, "playlist save");
    if receipt.post_restore_actual_sha256 != chosen.sha256
        || now.as_ref().map(|save| save.sha256.as_str()) != Some(chosen.sha256.as_str())
    {
        return Err(
            "The carried save does not match the chosen one; use Undo on the Saves page.".into(),
        );
    }
    Ok(receipt)
}

#[cfg(test)]
#[path = "multidisc_saves_tests.rs"]
mod tests;
