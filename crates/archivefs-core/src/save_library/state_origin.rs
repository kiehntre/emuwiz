//! What made a save state: the emulator, its version and exact build, and for
//! a libretro core the exact core file. One record format for every emulator
//! and every caller (Cheat Finder, the FS-UAE route, the Saves page).
//!
//! The version is for showing and organising; the build and core
//! fingerprints decide. A state goes back over its file automatically only
//! when [`compatibility`] proves the same emulator build (and core) would load
//! it. Otherwise the state is kept and the reason is shown; nothing is
//! hidden, and nothing incompatible is ever written.

use crate::persistent_state_inventory::StateEmulator;
use crate::save_snapshots::{SaveSnapshot, StateCompatibility};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The record kept inside a snapshot folder, beside `manifest.json`.
pub const SNAPSHOT_RECORD: &str = "state-origin.json";
const MAX_RECORD_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateOrigin {
    pub emulator: StateEmulator,
    /// As the emulator reports it, for showing; never guessed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_version: Option<String>,
    /// The emulator executable that made (or would load) the state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_executable: Option<PathBuf>,
    /// SHA-256 of that executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_build_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_path: Option<PathBuf>,
    /// SHA-256 of the exact libretro core file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_library_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_version: Option<String>,
}

/// A stored record: the origin, and the state bytes it describes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateOriginRecord {
    pub format_version: u32,
    /// SHA-256 of the state file this record describes. A record whose state
    /// has different bytes describes another state and is ignored.
    pub state_sha256: String,
    pub recorded_unix_seconds: u64,
    pub origin: StateOrigin,
}

fn same(a: &Option<String>, b: &Option<String>) -> Option<bool> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.eq_ignore_ascii_case(b)),
        _ => None,
    }
}

/// Whether a state made by `recorded` may be put back for `now` (the emulator
/// that would load it). `Same` needs the same emulator; the same exact build
/// (or, when neither side has a build fingerprint, the same reported
/// version); and, when either side used a core, the same exact core file.
pub fn compatibility(recorded: &StateOrigin, now: &StateOrigin) -> StateCompatibility {
    let unproven = |reason: String| StateCompatibility::Unproven(reason);
    if recorded.emulator != now.emulator {
        return unproven(format!(
            "it was made by {}, not {}",
            recorded.emulator.as_str(),
            now.emulator.as_str()
        ));
    }
    let shown = |origin: &StateOrigin| {
        origin
            .emulator_version
            .clone()
            .unwrap_or_else(|| "an unknown version".into())
    };
    let build = match (&recorded.emulator_build_sha256, &now.emulator_build_sha256) {
        (Some(_), Some(_)) => same(&recorded.emulator_build_sha256, &now.emulator_build_sha256),
        (None, None) => same(&recorded.emulator_version, &now.emulator_version),
        // One side fingerprinted, the other not: not the same proof.
        _ => None,
    };
    match build {
        Some(true) => {}
        Some(false) => {
            return unproven(format!(
                "it was made by {} {}, and {} {} would load it now",
                recorded.emulator.as_str(),
                shown(recorded),
                now.emulator.as_str(),
                shown(now)
            ));
        }
        None => {
            return unproven(format!(
                "EmuWiz cannot prove that {} {} is the build that made it",
                now.emulator.as_str(),
                shown(now)
            ));
        }
    }
    // A RetroArch state is written by its core: without the core's
    // fingerprint nothing is proved.
    if recorded.emulator == StateEmulator::RetroArch && recorded.core_sha256.is_none() {
        return unproven("EmuWiz did not record which core made it".into());
    }
    if recorded.core_sha256.is_some()
        || now.core_sha256.is_some()
        || recorded.core_path.is_some()
        || now.core_path.is_some()
    {
        match same(&recorded.core_sha256, &now.core_sha256) {
            Some(true) => {}
            Some(false) => {
                return unproven(format!(
                    "it was made with another {} core file",
                    recorded.core_library_name.as_deref().unwrap_or("libretro")
                ));
            }
            None => {
                return unproven("EmuWiz cannot prove the same core file would load it".into());
            }
        }
    }
    StateCompatibility::Same
}

/// The same emulator and core as `recorded`, as they are on disk now: the
/// recorded executable and core file are hashed again. `None` when nothing
/// was recorded to look at, or a file is gone or unreadable: then nothing is
/// proved and nothing is restored.
pub fn as_installed_now(recorded: &StateOrigin) -> Option<StateOrigin> {
    let executable = recorded.emulator_executable.as_ref()?;
    let mut now = recorded.clone();
    now.emulator_build_sha256 = Some(file_sha256(executable)?);
    if let Some(core) = &recorded.core_path {
        now.core_sha256 = Some(file_sha256(core)?);
    }
    Some(now)
}

fn file_sha256(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

/// Whether the state kept in `snapshot` may go back with the emulator and
/// core it recorded, as they are installed now.
pub fn compatibility_now(snapshot: &SaveSnapshot) -> StateCompatibility {
    let now = recorded_for_snapshot(snapshot).and_then(|recorded| as_installed_now(&recorded));
    snapshot_compatibility(snapshot, now.as_ref())
}

/// Writes `record` to `path` whole: a temporary file beside it, synced, then
/// renamed. An existing record is replaced only this way.
pub fn save(path: &Path, record: &StateOriginRecord) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))?;
    let bytes = serde_json::to_vec_pretty(record).map_err(|error| error.to_string())?;
    let staging = parent.join(format!(
        ".{}.partial-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("state-origin"),
        std::process::id()
    ));
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&staging, path)?;
        fs::File::open(parent)?.sync_all()
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&staging);
        return Err(format!("{} could not be written: {error}", path.display()));
    }
    Ok(())
}

/// Reads a record. A missing, linked, oversized or unreadable record is
/// `None`: the state is then of unknown origin, never assumed compatible.
pub fn load(path: &Path) -> Option<StateOriginRecord> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_RECORD_BYTES {
        return None;
    }
    let record: StateOriginRecord = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (record.format_version == 1).then_some(record)
}

/// Records what made the single state kept in `snapshot`.
pub fn record_for_snapshot(
    snapshot: &SaveSnapshot,
    origin: &StateOrigin,
    now_unix_seconds: u64,
) -> Result<(), String> {
    let [artifact] = snapshot.manifest.artifacts.as_slice() else {
        return Err("only a snapshot of one state file can carry its origin".into());
    };
    save(
        &snapshot.storage_path.join(SNAPSHOT_RECORD),
        &StateOriginRecord {
            format_version: 1,
            state_sha256: artifact.sha256.clone(),
            recorded_unix_seconds: now_unix_seconds,
            origin: origin.clone(),
        },
    )
}

/// What made the state kept in `snapshot`, if it was recorded for exactly
/// these bytes.
pub fn recorded_for_snapshot(snapshot: &SaveSnapshot) -> Option<StateOrigin> {
    let [artifact] = snapshot.manifest.artifacts.as_slice() else {
        return None;
    };
    let record = load(&snapshot.storage_path.join(SNAPSHOT_RECORD))?;
    record
        .state_sha256
        .eq_ignore_ascii_case(&artifact.sha256)
        .then_some(record.origin)
}

/// Whether the state in `snapshot` may go back for `now`. A snapshot with no
/// valid record is unproven, with the reason.
pub fn snapshot_compatibility(
    snapshot: &SaveSnapshot,
    now: Option<&StateOrigin>,
) -> StateCompatibility {
    let Some(recorded) = recorded_for_snapshot(snapshot) else {
        return StateCompatibility::Unproven(
            "EmuWiz did not record which emulator build made it".into(),
        );
    };
    let Some(now) = now else {
        return StateCompatibility::Unproven(
            "EmuWiz cannot tell which emulator build would load it now".into(),
        );
    };
    compatibility(&recorded, now)
}

#[cfg(test)]
mod tests;
