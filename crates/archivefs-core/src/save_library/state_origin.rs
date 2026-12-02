//! What made a save state: the emulator, its exact build, and for a libretro
//! core the exact core file. One record format for every emulator and every
//! caller (the Saves page, Cheat Finder, the FS-UAE route).
//!
//! A record is written only by [`record_after_run`], after a run EmuWiz itself
//! launched with that exact build, and only for states written during it. It
//! is kept in EmuWiz's own data, keyed by the state's SHA-256, so it describes
//! exactly those bytes wherever the state is copied or kept.
//!
//! Compatibility has three levels (owner, 2026-12-02):
//! - **Verified**: recorded, and the same emulator build and core would load
//!   it. Restored like any save.
//! - **Unknown**: no record, or not enough recorded (every state made before
//!   EmuWiz recorded, or outside EmuWiz). Never called compatible; it goes
//!   back only when the person explicitly chooses Try restore, after a
//!   verified backup of the current state, with Undo.
//!   A state made by another build of the same emulator or core is Unknown
//!   too: it may well load, and nothing proves either way.
//! - **Incompatible**: recorded as made by another emulator or another core,
//!   or (FS-UAE) tied to disk overlays a single file cannot carry. Kept and
//!   explained; never written over the current state.

use crate::persistent_state_inventory::StateEmulator;
use crate::save_snapshots::{SaveSnapshot, StateCompatibility, StateRestoreGate};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_RECORD_BYTES: u64 = 64 * 1024;

/// `<data dir>/state-origins`: one record per state, named by its SHA-256.
pub fn default_record_root() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("state-origins"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateOrigin {
    pub emulator: StateEmulator,
    /// As the emulator reports it, for showing only; never decides.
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

impl StateOrigin {
    /// Everything a Verified answer needs: the build's fingerprint, and for
    /// RetroArch the core's.
    fn fingerprinted(&self) -> bool {
        sha(&self.emulator_build_sha256).is_some()
            && (self.emulator != StateEmulator::RetroArch || sha(&self.core_sha256).is_some())
    }
}

/// A stored record: the origin, and the state bytes it describes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateOriginRecord {
    pub format_version: u32,
    /// SHA-256 of the state file this record describes.
    pub state_sha256: String,
    pub recorded_unix_seconds: u64,
    pub origin: StateOrigin,
    /// The run that wrote it had cheats on: shown, so a cheated state is never
    /// mistaken for clean progress. It does not change compatibility.
    #[serde(default)]
    pub made_with_cheats: bool,
}

/// A well-formed SHA-256, lower-cased; anything else counts as not recorded.
fn sha(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

/// Whether a state made by `recorded` will load for `now` (the emulator that
/// would load it). Versions are only shown; fingerprints decide.
pub fn compatibility(recorded: &StateOrigin, now: &StateOrigin) -> StateCompatibility {
    use StateCompatibility::{Incompatible, Unknown};
    let name = recorded.emulator.as_str();
    if recorded.emulator != now.emulator {
        return Incompatible(format!(
            "it was made by {name}, and {} would load it now",
            now.emulator.as_str()
        ));
    }
    let shown = |origin: &StateOrigin| {
        origin
            .emulator_version
            .clone()
            .unwrap_or_else(|| "another build".into())
    };
    match (
        sha(&recorded.emulator_build_sha256),
        sha(&now.emulator_build_sha256),
    ) {
        (Some(a), Some(b)) if a == b => {}
        // Another build may or may not load it: not proved either way.
        (Some(_), Some(_)) => {
            return Unknown(format!(
                "it was made by {name} {}, and {name} {} is installed now",
                shown(recorded),
                shown(now)
            ));
        }
        (None, _) => return Unknown(format!("EmuWiz did not record which {name} build made it")),
        (_, None) => {
            return Unknown(format!(
                "EmuWiz cannot tell which {name} build would load it now"
            ));
        }
    }
    if let (Some(a), Some(b)) = (&recorded.core_library_name, &now.core_library_name)
        && a != b
    {
        return Incompatible(format!("it was made with the {a} core, not {b}"));
    }
    let core_used = recorded.emulator == StateEmulator::RetroArch
        || recorded.core_sha256.is_some()
        || now.core_sha256.is_some()
        || recorded.core_path.is_some()
        || now.core_path.is_some();
    if core_used {
        match (sha(&recorded.core_sha256), sha(&now.core_sha256)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(_), Some(_)) => {
                return Unknown(format!(
                    "it was made with another build of the {} core",
                    recorded.core_library_name.as_deref().unwrap_or("libretro")
                ));
            }
            (None, _) => return Unknown("EmuWiz did not record which core made it".into()),
            (_, None) => {
                return Unknown("EmuWiz cannot tell which core file would load it now".into());
            }
        }
    }
    StateCompatibility::Verified
}

/// The emulator and core of `recorded`, as they are on disk now: the recorded
/// executable and core file are hashed again. `None` when something needed
/// was not recorded, or a file is gone or unreadable.
pub fn as_installed_now(recorded: &StateOrigin) -> Option<StateOrigin> {
    let executable = recorded.emulator_executable.as_ref()?;
    let mut now = recorded.clone();
    now.emulator_build_sha256 = Some(file_sha256(executable)?);
    match &recorded.core_path {
        Some(core) => now.core_sha256 = Some(file_sha256(core)?),
        // A core fingerprint with no file to look at, or a RetroArch state
        // with no core: nothing can be proved about the core now.
        None if recorded.core_sha256.is_some() || recorded.emulator == StateEmulator::RetroArch => {
            return None;
        }
        None => {}
    }
    Some(now)
}

/// Opens a regular file without following a link.
fn open_plain(path: &Path) -> std::io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

fn file_sha256(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    // Executables and cores are often links (e.g. /usr/bin/retroarch): the
    // file they lead to is what runs, so it is what is hashed.
    let mut file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Some(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// SHA-256 of a state file itself, which is never followed through a link.
fn state_sha256(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = open_plain(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex(&hasher.finalize()))
}

fn record_path(root: &Path, state_sha256: &str) -> Option<PathBuf> {
    let sha = sha(&Some(state_sha256.to_string()))?;
    Some(root.join(format!("{sha}.json")))
}

static NONCE: AtomicU64 = AtomicU64::new(0);

/// Writes `record` to `path` whole: a temporary file of this call's own
/// beside it, synced, then renamed. Only that temporary file is ever removed.
pub fn save(path: &Path, record: &StateOriginRecord) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))?;
    let bytes = serde_json::to_vec_pretty(record).map_err(|error| error.to_string())?;
    let staging = parent.join(format!(
        ".{}.partial-{}-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("state-origin"),
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut created = false;
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staging)?;
        created = true;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&staging, path)?;
        created = false;
        fs::File::open(parent)?.sync_all()
    })();
    if let Err(error) = written {
        if created {
            let _ = fs::remove_file(&staging);
        }
        return Err(format!("{} could not be written: {error}", path.display()));
    }
    Ok(())
}

/// Reads a record. A missing, linked, oversized or unreadable record is
/// `None`: the state is then of unknown origin, never assumed compatible.
pub fn load(path: &Path) -> Option<StateOriginRecord> {
    let file = open_plain(path).ok()?;
    if file.metadata().ok()?.len() > MAX_RECORD_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let record: StateOriginRecord = serde_json::from_slice(&bytes).ok()?;
    (record.format_version == 1).then_some(record)
}

/// After a run EmuWiz launched with `origin` (its exact, fingerprinted build
/// and core) that started at `launched_unix_seconds`: records `origin` for
/// each of `states` written during the run. A state not changed since the
/// launch is left alone, so an older state is never certified by a later run.
/// Returns how many were recorded.
pub fn record_after_run(
    root: &Path,
    states: &[PathBuf],
    origin: &StateOrigin,
    made_with_cheats: bool,
    launched_unix_seconds: u64,
    now_unix_seconds: u64,
) -> Result<usize, String> {
    if !origin.fingerprinted() {
        return Err("the emulator build (and core) was not fingerprinted".into());
    }
    let mut recorded = 0;
    for state in states {
        let Ok(metadata) = fs::symlink_metadata(state) else {
            continue;
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        if !metadata.is_file() || modified.is_none_or(|m| m < launched_unix_seconds) {
            continue;
        }
        let state_sha = state_sha256(state)?;
        let path = record_path(root, &state_sha).ok_or("bad state fingerprint")?;
        fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
        save(
            &path,
            &StateOriginRecord {
                format_version: 1,
                state_sha256: state_sha,
                recorded_unix_seconds: now_unix_seconds,
                origin: origin.clone(),
                made_with_cheats,
            },
        )?;
        recorded += 1;
    }
    Ok(recorded)
}

/// The record EmuWiz kept for the state with these bytes, if any.
pub fn record_for_sha(root: &Path, state_sha256: &str) -> Option<StateOriginRecord> {
    let record = load(&record_path(root, state_sha256)?)?;
    record
        .state_sha256
        .eq_ignore_ascii_case(state_sha256)
        .then_some(record)
}

/// What made the state with these bytes, if EmuWiz recorded it.
pub fn recorded_for_sha(root: &Path, state_sha256: &str) -> Option<StateOrigin> {
    record_for_sha(root, state_sha256).map(|record| record.origin)
}

/// Whether the state kept in `snapshot` was written by a run with cheats on,
/// as EmuWiz recorded it.
pub fn made_with_cheats(root: &Path, snapshot: &SaveSnapshot) -> bool {
    snapshot_sha(snapshot)
        .and_then(|sha| record_for_sha(root, sha))
        .is_some_and(|record| record.made_with_cheats)
}

/// Whether the state with these bytes will load for `now`.
pub fn compatibility_of_sha(
    root: &Path,
    state_sha256: &str,
    now: Option<&StateOrigin>,
) -> StateCompatibility {
    let Some(recorded) = recorded_for_sha(root, state_sha256) else {
        return StateCompatibility::Unknown(
            "EmuWiz did not see which emulator build made it".into(),
        );
    };
    let Some(now) = now else {
        return StateCompatibility::Unknown(
            "EmuWiz cannot tell which emulator build would load it now".into(),
        );
    };
    compatibility(&recorded, now)
}

/// Whether the live state at `path` will load for `now` (the build and core
/// the caller's launch resolved). The file is only read, never through a link.
pub fn compatibility_of_path(
    root: &Path,
    path: &Path,
    now: Option<&StateOrigin>,
) -> StateCompatibility {
    match state_sha256(path) {
        Ok(state_sha) => compatibility_of_sha(root, &state_sha, now),
        Err(why) => StateCompatibility::Unknown(format!("it could not be read: {why}")),
    }
}

/// The single state kept in `snapshot`, by its recorded bytes.
fn snapshot_sha(snapshot: &SaveSnapshot) -> Option<&str> {
    match snapshot.manifest.artifacts.as_slice() {
        [artifact] => Some(artifact.sha256.as_str()),
        _ => None,
    }
}

/// Why a single FS-UAE state file cannot go back on its own: a game that
/// wrote to its disks keeps them as overlays (`.sdf`) beside its states, and
/// the state depends on them. Fails closed when the folder cannot be read.
pub fn fs_uae_overlay_reason(state: &Path) -> Option<String> {
    let folder = state.parent()?;
    let Ok(entries) = fs::read_dir(folder) else {
        return Some("its folder could not be checked for disk overlays".into());
    };
    let other = entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        !name.starts_with('.') && !name.ends_with(".uss")
    });
    other.then(|| {
        "FS-UAE keeps disk changes beside its states, and one state file cannot bring them back"
            .into()
    })
}

/// The gate for restoring the state kept in `snapshot` now: its recorded
/// origin against that emulator build and core as installed now, and
/// `try_unknown` only as the person chose it.
pub fn gate_now(root: &Path, snapshot: &SaveSnapshot, try_unknown: bool) -> StateRestoreGate {
    let compatibility = match snapshot_sha(snapshot) {
        None => {
            StateCompatibility::Incompatible("only a snapshot of one state file can go back".into())
        }
        Some(state_sha) => {
            let now = recorded_for_sha(root, state_sha).and_then(|r| as_installed_now(&r));
            compatibility_of_sha(root, state_sha, now.as_ref())
        }
    };
    let fs_uae = snapshot
        .manifest
        .emulator
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case("fs-uae"));
    let compatibility = match fs_uae
        .then(|| fs_uae_overlay_reason(&snapshot.manifest.original_save_path))
        .flatten()
    {
        Some(reason) => StateCompatibility::Incompatible(reason),
        None => compatibility,
    };
    StateRestoreGate {
        compatibility,
        try_unknown,
    }
}

#[cfg(test)]
mod tests;
