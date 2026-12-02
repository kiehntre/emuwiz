//! Which emulator version and build wrote each save state in a folder, so
//! states are never hidden after an emulator update and are never loaded
//! into an uncertain version without the person's say (owner decision
//! 2026-12-02).
//!
//! The record (`.emuwiz-states.json`) lives beside the states. It is reusable
//! by any emulator whose states EmuWiz keeps in a folder of its own; FS-UAE's
//! zipped-IPF route is the first user.
//!
//! - Organisation is by emulator *version*; the exact build fingerprint
//!   (SHA-256 of the executable) is kept as compatibility metadata.
//! - A state is compatible with the running emulator when the same version
//!   wrote it, or when the person has already confirmed that pair
//!   ([`accept`]): the "established" pairs. Anything else is uncertain and
//!   is shown with a warning; nothing is hidden or deleted.
//! - Before an emulator that may load an uncertain state starts,
//!   [`backup_states`] copies every state aside, so a failed load can never
//!   damage the original.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The record's file name inside a states folder.
pub const RECORD_FILE: &str = ".emuwiz-states.json";
/// Backups go in this sub-folder, one folder per backup.
pub const BACKUP_FOLDER: &str = ".emuwiz-backups";
const RECORD_VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 1024 * 1024;

/// One emulator build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmulatorBuild {
    pub emulator: String,
    /// The version it reports, when known.
    pub version: Option<String>,
    /// SHA-256 of the executable (compatibility metadata only).
    pub build_sha256: String,
}

impl EmulatorBuild {
    fn label(&self) -> String {
        match &self.version {
            Some(version) => format!("{} {version}", self.emulator),
            None => format!("{} (unknown version)", self.emulator),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StateRecord {
    pub version: u32,
    /// The build EmuWiz last started with this folder; states that appear
    /// afterwards are attributed to it.
    pub last_launch: Option<EmulatorBuild>,
    /// State file name → the build that wrote it (`None`: written before
    /// EmuWiz kept a record, origin unknown).
    pub states: BTreeMap<String, Option<EmulatorBuild>>,
    /// Version pairs `(written by, loaded in)` the person confirmed.
    pub accepted: Vec<(String, String)>,
}

/// How a state relates to the emulator about to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compatibility {
    /// The same version wrote it.
    SameVersion,
    /// The person already confirmed this version pair.
    Established,
    /// Another (or an unknown) version wrote it.
    Uncertain { written_by: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateEntry {
    pub file: String,
    pub compatibility: Compatibility,
}

fn record_path(folder: &Path) -> PathBuf {
    folder.join(RECORD_FILE)
}

/// Reads a folder's record; an absent or unreadable one is empty (states
/// it does not list are then of unknown origin, never hidden).
pub fn load(folder: &Path) -> StateRecord {
    let Ok(file) =
        crate::launch::process_spawn::open_regular_file_nonblocking(&record_path(folder))
    else {
        return StateRecord::default();
    };
    let mut bytes = Vec::new();
    use std::io::Read;
    if file.take(MAX_RECORD_BYTES).read_to_end(&mut bytes).is_err() {
        return StateRecord::default();
    }
    serde_json::from_slice::<StateRecord>(&bytes)
        .ok()
        .filter(|record| record.version == RECORD_VERSION)
        .unwrap_or_default()
}

fn save(folder: &Path, record: &StateRecord) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(record).map_err(|error| error.to_string())?;
    let temporary = tempfile::Builder::new()
        .prefix(".emuwiz-states-")
        .tempfile_in(folder)
        .map_err(|error| format!("The save-state record could not be written: {error}"))?;
    use std::io::Write;
    temporary
        .as_file()
        .write_all(&json)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|error| format!("The save-state record could not be written: {error}"))?;
    temporary.persist(record_path(folder)).map_err(|error| {
        format!(
            "The save-state record could not be written: {}",
            error.error
        )
    })?;
    Ok(())
}

/// The state files in `folder` (regular files only, top level).
fn state_files(folder: &Path, is_state: &dyn Fn(&Path) -> bool) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| is_state(path))
        .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
        .collect();
    files.sort();
    files
}

/// Brings the record up to date with the folder: states it has not seen
/// are attributed to the build last started here (or marked unknown).
/// Removed states drop out of the record; nothing on disk is touched.
fn reconcile(folder: &Path, record: &mut StateRecord, is_state: &dyn Fn(&Path) -> bool) {
    let present = state_files(folder, is_state);
    record.states.retain(|file, _| present.contains(file));
    for file in present {
        record
            .states
            .entry(file)
            .or_insert_with(|| record.last_launch.clone());
    }
}

/// Every state in `folder`, each with its compatibility with `current`.
/// Read only.
pub fn entries(
    folder: &Path,
    current: &EmulatorBuild,
    is_state: &dyn Fn(&Path) -> bool,
) -> Vec<StateEntry> {
    let mut record = load(folder);
    reconcile(folder, &mut record, is_state);
    record
        .states
        .iter()
        .map(|(file, written)| StateEntry {
            file: file.clone(),
            compatibility: compatibility(&record, written.as_ref(), current),
        })
        .collect()
}

fn compatibility(
    record: &StateRecord,
    written: Option<&EmulatorBuild>,
    current: &EmulatorBuild,
) -> Compatibility {
    let Some(written) = written else {
        return Compatibility::Uncertain {
            written_by: "an unknown emulator version".into(),
        };
    };
    if written.emulator == current.emulator
        && written.version.is_some()
        && written.version == current.version
    {
        return Compatibility::SameVersion;
    }
    if written.emulator == current.emulator
        && record.accepted.iter().any(|(from, to)| {
            Some(from) == written.version.as_ref() && Some(to) == current.version.as_ref()
        })
    {
        return Compatibility::Established;
    }
    Compatibility::Uncertain {
        written_by: written.label(),
    }
}

/// Whether any state needs the person's confirmation before `current` runs.
pub fn needs_confirmation(entries: &[StateEntry]) -> bool {
    entries
        .iter()
        .any(|entry| matches!(entry.compatibility, Compatibility::Uncertain { .. }))
}

/// Records that the person chose to try the states written by other
/// versions in `current`: those version pairs become established.
pub fn accept(
    folder: &Path,
    current: &EmulatorBuild,
    is_state: &dyn Fn(&Path) -> bool,
) -> Result<(), String> {
    let mut record = load(folder);
    reconcile(folder, &mut record, is_state);
    let Some(to) = current.version.clone() else {
        return Err(
            "This emulator's version is unknown, so the choice cannot be remembered.".into(),
        );
    };
    let pairs: Vec<(String, String)> = record
        .states
        .values()
        .flatten()
        .filter(|written| written.emulator == current.emulator)
        .filter_map(|written| written.version.clone())
        .filter(|from| *from != to)
        .map(|from| (from, to.clone()))
        .collect();
    for pair in pairs {
        if !record.accepted.contains(&pair) {
            record.accepted.push(pair);
        }
    }
    save(folder, &record)
}

/// Copies every state into a new backup folder beside them and returns it,
/// or `None` when there is nothing to copy. Originals are never moved.
pub fn backup_states(
    folder: &Path,
    is_state: &dyn Fn(&Path) -> bool,
) -> Result<Option<PathBuf>, String> {
    let files = state_files(folder, is_state);
    if files.is_empty() {
        return Ok(None);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let backup = folder.join(BACKUP_FOLDER).join(stamp.to_string());
    fs::create_dir_all(&backup)
        .map_err(|error| format!("The save-state backup could not be made: {error}"))?;
    for file in files {
        fs::copy(folder.join(&file), backup.join(&file))
            .map_err(|error| format!("{file} could not be backed up: {error}"))?;
    }
    Ok(Some(backup))
}

/// Called just before `current` starts with `folder`: records the states
/// present and the build now starting (so states it writes are attributed
/// to it).
pub fn begin_launch(
    folder: &Path,
    current: &EmulatorBuild,
    is_state: &dyn Fn(&Path) -> bool,
) -> Result<(), String> {
    let mut record = load(folder);
    record.version = RECORD_VERSION;
    reconcile(folder, &mut record, is_state);
    record.last_launch = Some(current.clone());
    save(folder, &record)
}

/// The version an executable states in its own bytes, e.g. `FS-UAE 3.1.66`
/// for `marker` `"FS-UAE "`. Read only; never runs the program.
pub fn version_in_executable(path: &Path, marker: &str, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    let file = crate::launch::process_spawn::open_regular_file_nonblocking(path).ok()?;
    let mut bytes = Vec::new();
    file.take(max_bytes).read_to_end(&mut bytes).ok()?;
    let marker = marker.as_bytes();
    bytes
        .windows(marker.len())
        .enumerate()
        .find_map(|(at, window)| {
            if window != marker {
                return None;
            }
            let rest = &bytes[at + marker.len()..];
            let version: String = rest
                .iter()
                .take_while(|b| b.is_ascii_digit() || **b == b'.')
                .map(|b| char::from(*b))
                .collect();
            (version.contains('.') && version.as_bytes()[0].is_ascii_digit()).then_some(version)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_uss(path: &Path) -> bool {
        path.extension().is_some_and(|e| e == "uss")
    }

    fn build(version: &str, sha: &str) -> EmulatorBuild {
        EmulatorBuild {
            emulator: "FS-UAE".into(),
            version: Some(version.into()),
            build_sha256: sha.into(),
        }
    }

    #[test]
    fn an_update_keeps_older_states_visible_and_warns_until_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let old = build("3.1.66", "aa");
        begin_launch(folder, &old, &is_uss).unwrap();
        fs::write(folder.join("Saved State 1.uss"), b"state").unwrap();

        // Same version, another build: compatible.
        let rebuilt = build("3.1.66", "bb");
        let same = entries(folder, &rebuilt, &is_uss);
        assert_eq!(same.len(), 1);
        assert_eq!(same[0].compatibility, Compatibility::SameVersion);
        assert!(!needs_confirmation(&same));

        // A new version: still listed, uncertain.
        let new = build("3.2.0", "cc");
        let listed = entries(folder, &new, &is_uss);
        assert_eq!(listed.len(), 1, "never hidden");
        assert_eq!(
            listed[0].compatibility,
            Compatibility::Uncertain {
                written_by: "FS-UAE 3.1.66".into()
            }
        );
        assert!(needs_confirmation(&listed));

        // The person tries them: originals are backed up, the pair is
        // remembered as established.
        let backup = backup_states(folder, &is_uss).unwrap().unwrap();
        assert_eq!(
            fs::read(backup.join("Saved State 1.uss")).unwrap(),
            b"state"
        );
        accept(folder, &new, &is_uss).unwrap();
        let after = entries(folder, &new, &is_uss);
        assert_eq!(after[0].compatibility, Compatibility::Established);
        assert!(
            folder.join("Saved State 1.uss").exists(),
            "the original stays"
        );
    }

    #[test]
    fn states_found_without_a_record_are_of_unknown_origin_not_hidden() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Saved State 2.uss"), b"native").unwrap();
        fs::write(dir.path().join("notes.txt"), b"not a state").unwrap();
        let listed = entries(dir.path(), &build("3.1.66", "aa"), &is_uss);
        assert_eq!(listed.len(), 1);
        assert!(matches!(
            listed[0].compatibility,
            Compatibility::Uncertain { .. }
        ));
    }

    #[test]
    fn the_version_is_read_from_the_executables_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("fs-uae");
        fs::write(&exe, b"\x7fELF....FS-UAE 3.1.66\0more FS-UAE x").unwrap();
        assert_eq!(
            version_in_executable(&exe, "FS-UAE ", 1 << 20).as_deref(),
            Some("3.1.66")
        );
        fs::write(&exe, b"no version here FS-UAE beta").unwrap();
        assert_eq!(version_in_executable(&exe, "FS-UAE ", 1 << 20), None);
    }
}
