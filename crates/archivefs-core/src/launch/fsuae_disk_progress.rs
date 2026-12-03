//! A game's in-game disk progress follows the game across FS-UAE versions.
//!
//! FS-UAE keeps the writes a game makes to its disks (`<disk>.sdf`) in the
//! same folder as its save states, and has no option to put them apart
//! (measured, FS-UAE 3.1.66). States stay in one folder per FS-UAE version
//! ([`super::fsuae_ipf_zip::states_folder`]); the disk progress also has one
//! canonical copy per game, beside the version folders:
//!
//! `<states root>/fs-uae/progress/<content digest>/<disk>.sdf`
//!
//! with `sync.json`, which records, per disk, the canonical copy's digest and
//! the digest each version folder had when it was last synchronised.
//!
//! - Before a launch, progress any version made since its last sync is taken
//!   into the canonical copy, then the canonical copy is put into the folder
//!   of the version about to run. This also recovers progress left behind by
//!   an unexpected shutdown.
//! - After a normal exit, the progress that version made is taken back.
//! - Progress made in two places since they last agreed, or in a disk format
//!   that does not match, is never merged or overwritten: it is a conflict,
//!   Play waits, and the person chooses which to keep.
//! - Every copy that is replaced is first kept under `kept/`, never deleted.
//!   Save states (`.uss`) are never copied between versions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::fsuae_ipf_zip::{
    FSUAE_FOLDER, FsUaeBuild, create_private_folder, game_folder, is_fsuae_overlay, states_folder,
};

/// Beside the version folders; never a version name (those are digits and
/// dots, or `unknown-…`).
pub(crate) const PROGRESS_FOLDER: &str = "progress";
const RECORD: &str = "sync.json";
const KEPT: &str = "kept";
/// Inside `kept/`: damaged backups the person set aside, never deleted.
const DAMAGED: &str = "damaged";
/// Marks an unreadable canonical copy in [`DamagedBackup::name`]; kept
/// copies are named `<16 hex>-<disk>`, so the two never meet.
const CANONICAL_PREFIX: &str = "progress:";
/// A larger overlay is not a floppy's.
const MAX_OVERLAY_BYTES: u64 = 16 * 1024 * 1024;
/// The overlay formats FS-UAE writes (UAE extended ADF, MFM or sector).
const FORMATS: [&[u8; 8]; 2] = [b"UAE-1ADF", b"UAE--ADF"];

/// Who holds one candidate copy of a disk's progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressCandidate {
    /// An FS-UAE version folder name, or [`EMUWIZ_COPY`].
    pub source: String,
    pub sha256: String,
}

/// The canonical copy's name as a [`ProgressCandidate::source`].
pub const EMUWIZ_COPY: &str = "EmuWiz's copy";

/// Progress for one disk that EmuWiz will not choose by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressConflict {
    pub disk: String,
    pub candidates: Vec<ProgressCandidate>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    format_version: u32,
    disks: BTreeMap<String, DiskRecord>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DiskRecord {
    canonical: Option<String>,
    /// Version folder → the digest it had at its last sync.
    versions: BTreeMap<String, String>,
    conflict: Option<Vec<ProgressCandidate>>,
}

/// This game's canonical progress folder.
pub fn progress_folder(states_root: &Path, game_key: &str) -> PathBuf {
    states_root
        .join(FSUAE_FOLDER)
        .join(PROGRESS_FOLDER)
        .join(game_folder(game_key))
}

/// Before `build` starts the game: take in progress made elsewhere, then put
/// the canonical copy in `build`'s folder. Refuses, changing nothing more,
/// while any disk's progress waits for the person's choice.
pub fn prepare_for_launch(
    states_root: &Path,
    build: &FsUaeBuild,
    game_key: &str,
) -> Result<(), String> {
    let conflicts = take_in(states_root, game_key)?;
    if !conflicts.is_empty() {
        return Err(conflict_message(&conflicts));
    }
    put_out(states_root, build, game_key)
}

/// After a normal exit: take in the progress the run made.
pub fn save_after_exit(states_root: &Path, game_key: &str) -> Result<(), String> {
    take_in(states_root, game_key).map(|_| ())
}

/// Disks whose progress waits for a choice. Read only.
pub fn conflicts(states_root: &Path, game_key: &str) -> Vec<ProgressConflict> {
    read_record(&progress_folder(states_root, game_key))
        .map(|record| conflicts_in(&record))
        .unwrap_or_default()
}

/// How many disks have a canonical copy. Read only.
pub fn kept_disks(states_root: &Path, game_key: &str) -> usize {
    read_record(&progress_folder(states_root, game_key)).map_or(0, |record| {
        record
            .disks
            .values()
            .filter(|disk| disk.canonical.is_some())
            .count()
    })
}

/// A backup under `kept/` that no longer holds what its name records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamagedBackup {
    /// The entry's name under `kept/`.
    pub name: String,
    pub path: PathBuf,
}

/// Backups that fail their check: not a regular file, unreadable without
/// following links, or whose SHA-256 does not start with the digest their
/// name records. Read only.
pub fn damaged_backups(states_root: &Path, game_key: &str) -> Vec<DamagedBackup> {
    let folder = progress_folder(states_root, game_key);
    let kept = folder.join(KEPT);
    let mut damaged: Vec<DamagedBackup> = read_record(&folder)
        .map(|record| record.disks.into_keys().collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|disk| {
            let path = folder.join(&disk);
            (std::fs::symlink_metadata(&path).is_ok() && read_overlay(&path).is_none()).then(|| {
                DamagedBackup {
                    name: format!("{CANONICAL_PREFIX}{disk}"),
                    path,
                }
            })
        })
        .collect();
    let Ok(entries) = std::fs::read_dir(&kept) else {
        return damaged;
    };
    damaged.extend(entries.flatten().filter_map(|entry| {
        let name = entry.file_name().to_str()?.to_string();
        if name == DAMAGED {
            return None;
        }
        let path = entry.path();
        (!kept_entry_verifies(&path, &name)).then_some(DamagedBackup { name, path })
    }));
    damaged.sort_by(|a, b| a.name.cmp(&b.name));
    damaged
}

/// Moves one damaged backup, as it is, into `kept/damaged/` under a name
/// that never replaces anything, then makes and verifies the fresh backups
/// the blocked replacement needed. Never deletes or overwrites anything.
/// Returns where the damaged backup now is.
pub fn set_aside_damaged_backup(
    states_root: &Path,
    game_key: &str,
    name: &str,
) -> Result<PathBuf, String> {
    let folder = progress_folder(states_root, game_key);
    let Some(backup) = damaged_backups(states_root, game_key)
        .into_iter()
        .find(|backup| backup.name == name)
    else {
        return Err(
            "That backup is not damaged, or is no longer there; nothing was changed.".into(),
        );
    };
    let aside = folder.join(KEPT).join(DAMAGED);
    create_private_folder(&aside)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let target = aside.join(format!(
        "{stamp}-{}",
        name.strip_prefix(CANONICAL_PREFIX).unwrap_or(name)
    ));
    rename_no_replace(&backup.path, &target).map_err(|error| {
        format!(
            "The damaged backup could not be set aside ({error}); it is still at {}. Nothing was changed.",
            backup.path.display()
        )
    })?;
    take_in(states_root, game_key).map_err(|error| {
        format!(
            "The damaged backup was set aside at {}, but the progress could not be backed up again: {error}",
            target.display()
        )
    })?;
    Ok(target)
}

/// The person's answer to a conflict: `sha256` becomes the canonical copy,
/// and every version folder takes it at its next launch. Every other copy
/// stays under `kept/`.
pub fn choose(states_root: &Path, game_key: &str, disk: &str, sha256: &str) -> Result<(), String> {
    let folder = progress_folder(states_root, game_key);
    let mut record = read_record(&folder)?;
    let entry = record
        .disks
        .get_mut(disk)
        .ok_or("This disk has no progress to choose.")?;
    let offered = entry
        .conflict
        .as_ref()
        .is_some_and(|candidates| candidates.iter().any(|c| c.sha256 == sha256));
    if !offered {
        return Err("That copy is not one of the choices.".into());
    }
    let bytes = read_no_follow(&kept_path(&folder, disk, sha256))
        .map_err(|error| format!("The chosen copy could not be read: {error}"))?;
    if hex(&Sha256::digest(&bytes)) != sha256 {
        return Err("The chosen copy changed; nothing was changed.".into());
    }
    write_canonical(&folder, disk, &bytes)?;
    entry.canonical = Some(sha256.to_string());
    // Each version folder now counts as behind: it takes the choice at its
    // next launch, and its own copy is already kept.
    for (version, path) in version_folders(states_root, game_key) {
        if let Some((sha, _)) = read_overlay(&path.join(disk)) {
            entry.versions.insert(version, sha);
        }
    }
    entry.conflict = None;
    write_record(&folder, &record)
}

fn take_in(states_root: &Path, game_key: &str) -> Result<Vec<ProgressConflict>, String> {
    let folder = progress_folder(states_root, game_key);
    let mut record = read_record(&folder)?;
    let versions = version_folders(states_root, game_key);
    let mut names: BTreeSet<String> = record.disks.keys().cloned().collect();
    for (_, path) in &versions {
        names.extend(overlay_names(path));
    }
    let mut changed_anything = false;
    for name in names {
        let canonical = read_overlay(&folder.join(&name));
        let entry = record.disks.entry(name.clone()).or_default();
        if entry.conflict.is_some() {
            continue;
        }
        // Something is there but cannot be read as an overlay (unreadable,
        // too large, a link or a folder): it cannot be backed up, so it is
        // never replaced. Game details offers to set it aside.
        if canonical.is_none() && std::fs::symlink_metadata(folder.join(&name)).is_ok() {
            return Err(format!(
                "EmuWiz's copy of the disk progress for {name} cannot be read, so it cannot be backed up before it would be replaced; nothing was changed. It is at {}. In Game details, choose \"Set the damaged backup aside and continue\", then press Play again.",
                folder.join(&name).display()
            ));
        }
        // An earlier take-in that wrote the canonical copy but stopped before
        // `sync.json` was saved: adopt the copy it wrote, so no version is
        // handed the older progress as if it were current.
        if let Some((c, _)) = &canonical
            && entry.canonical.as_ref() != Some(c)
            && interrupted_take_in(&folder, &name, entry, c, &versions)
        {
            entry.canonical = Some(c.clone());
            changed_anything = true;
        }
        // EmuWiz's copy disagrees with its record and no interrupted save
        // explains it (edited outside EmuWiz, or played on after a crash):
        // keep every copy and ask, like any other conflict.
        if entry.canonical.is_some()
            && canonical.as_ref().map(|(c, _)| c) != entry.canonical.as_ref()
        {
            let candidates = unexplained_candidates(&folder, &name, &canonical, &versions)?;
            if candidates.is_empty() {
                // No copy of this disk's progress is left anywhere: there is
                // nothing to choose and nothing to lose.
                entry.canonical = None;
            } else {
                entry.conflict = Some(candidates);
            }
            changed_anything = true;
            continue;
        }
        // Progress a version made since it last agreed with the canonical copy.
        let mut made: Vec<(String, String, Vec<u8>)> = Vec::new();
        for (version, path) in &versions {
            let Some((sha, bytes)) = read_overlay(&path.join(&name)) else {
                continue;
            };
            if canonical.as_ref().is_some_and(|(c, _)| *c == sha) {
                if entry.versions.get(version) != Some(&sha) {
                    entry.versions.insert(version.clone(), sha);
                    changed_anything = true;
                }
                continue;
            }
            if entry.versions.get(version) == Some(&sha) {
                continue; // only behind; it catches up at its next launch
            }
            made.push((version.clone(), sha, bytes));
        }
        if made.is_empty() {
            continue;
        }
        changed_anything = true;
        let distinct: BTreeSet<&String> = made.iter().map(|(_, sha, _)| sha).collect();
        let from_the_canonical = made.iter().all(|(version, _, bytes)| {
            match (&canonical, entry.versions.get(version)) {
                (None, _) => known_format(bytes),
                (Some((c, c_bytes)), Some(last)) => c == last && same_format(c_bytes, bytes),
                (Some(_), None) => false,
            }
        });
        if distinct.len() == 1 && from_the_canonical {
            let (_, sha, bytes) = &made[0];
            if let Some((c, c_bytes)) = &canonical {
                keep(&folder, &name, c, c_bytes)?;
            }
            write_canonical(&folder, &name, bytes)?;
            entry.canonical = Some(sha.clone());
            for (version, sha, _) in &made {
                entry.versions.insert(version.clone(), sha.clone());
            }
            continue;
        }
        // Not EmuWiz's to decide: keep every copy and ask.
        let mut candidates = Vec::new();
        if let Some((c, c_bytes)) = &canonical {
            keep(&folder, &name, c, c_bytes)?;
            candidates.push(ProgressCandidate {
                source: EMUWIZ_COPY.into(),
                sha256: c.clone(),
            });
        }
        for (version, sha, bytes) in &made {
            keep(&folder, &name, sha, bytes)?;
            candidates.push(ProgressCandidate {
                source: version.clone(),
                sha256: sha.clone(),
            });
        }
        entry.conflict = Some(candidates);
    }
    if changed_anything {
        write_record(&folder, &record)?;
    }
    Ok(conflicts_in(&record))
}

fn put_out(states_root: &Path, build: &FsUaeBuild, game_key: &str) -> Result<(), String> {
    let folder = progress_folder(states_root, game_key);
    let mut record = read_record(&folder)?;
    let version = build.folder_name();
    let here = states_folder(states_root, build, game_key);
    let mut changed_anything = false;
    for (name, entry) in &mut record.disks {
        let Some(sha) = entry.canonical.clone() else {
            continue;
        };
        // Checked before anything else: a version that already holds the
        // recorded digest must not start while EmuWiz's copy disagrees.
        let Some((_, bytes)) = read_overlay(&folder.join(name)).filter(|(c, _)| *c == sha) else {
            return Err(format!(
                "EmuWiz's copy of the disk progress for {name} does not match its record (changed outside EmuWiz, or an earlier save was interrupted); nothing was changed. The copy is at {}.",
                folder.join(name).display()
            ));
        };
        let target = here.join(name);
        let current = read_overlay(&target);
        if current.as_ref().is_some_and(|(c, _)| *c == sha) {
            if entry.versions.get(&version) != Some(&sha) {
                entry.versions.insert(version.clone(), sha);
                changed_anything = true;
            }
            continue;
        }
        create_private_folder(&here)?;
        match current {
            Some((old, old_bytes)) => {
                // Behind, never ahead: progress made here was taken in above.
                keep(&folder, name, &old, &old_bytes)?;
                super::game_working_copy::replace_whole(&target, &bytes)
            }
            None => super::game_working_copy::create_whole(&target, &bytes),
        }
        .map_err(|error| format!("The disk progress could not be prepared: {error}"))?;
        entry.versions.insert(version.clone(), sha);
        changed_anything = true;
    }
    if changed_anything {
        write_record(&folder, &record)?;
    }
    Ok(())
}

/// The canonical copy differs from its record only because EmuWiz wrote it
/// and stopped before saving `sync.json`: the copy it replaced was kept first
/// and verifies (or there was none), and the new copy came from a version
/// folder that still holds it, in a format EmuWiz writes. Anything else is
/// left for [`put_out`] to refuse.
fn interrupted_take_in(
    folder: &Path,
    name: &str,
    entry: &DiskRecord,
    written: &str,
    versions: &[(String, PathBuf)],
) -> bool {
    let replaced_was_kept = entry
        .canonical
        .as_ref()
        .is_none_or(|old| kept_copy_verifies(&kept_path(folder, name, old), old));
    let from_a_version = versions.iter().any(|(_, path)| {
        read_overlay(&path.join(name))
            .is_some_and(|(sha, bytes)| sha == written && known_format(&bytes))
    });
    replaced_was_kept && from_a_version
}

/// Every distinct copy of a disk's progress, each kept and verified first:
/// EmuWiz's own copy (when it is readable) and each version folder's.
fn unexplained_candidates(
    folder: &Path,
    name: &str,
    canonical: &Option<(String, Vec<u8>)>,
    versions: &[(String, PathBuf)],
) -> Result<Vec<ProgressCandidate>, String> {
    let mut candidates = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some((c, c_bytes)) = canonical {
        keep(folder, name, c, c_bytes)?;
        seen.insert(c.clone());
        candidates.push(ProgressCandidate {
            source: EMUWIZ_COPY.into(),
            sha256: c.clone(),
        });
    }
    for (version, path) in versions {
        let Some((sha, bytes)) = read_overlay(&path.join(name)) else {
            continue;
        };
        if !known_format(&bytes) || !seen.insert(sha.clone()) {
            continue;
        }
        keep(folder, name, &sha, &bytes)?;
        candidates.push(ProgressCandidate {
            source: version.clone(),
            sha256: sha,
        });
    }
    Ok(candidates)
}

fn conflicts_in(record: &Record) -> Vec<ProgressConflict> {
    record
        .disks
        .iter()
        .filter_map(|(disk, entry)| {
            entry.conflict.as_ref().map(|candidates| ProgressConflict {
                disk: disk.clone(),
                candidates: candidates.clone(),
            })
        })
        .collect()
}

fn conflict_message(conflicts: &[ProgressConflict]) -> String {
    let disks: Vec<&str> = conflicts.iter().map(|c| c.disk.as_str()).collect();
    format!(
        "This game's disk progress ({}) differs between its copies and EmuWiz cannot tell which is the one to continue with (changed in more than one place, outside EmuWiz, or in a form EmuWiz cannot compare). Every copy is kept. Choose which to continue with on this page, then press Play again; until you choose, nothing is changed.",
        disks.join(", ")
    )
}

/// `(version folder name, this game's folder in it)`, never through a link.
fn version_folders(states_root: &Path, game_key: &str) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(states_root.join(FSUAE_FOLDER)) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            let folder = entry.path().join(game_folder(game_key));
            (name != PROGRESS_FOLDER
                && std::fs::symlink_metadata(&folder).is_ok_and(|meta| meta.is_dir()))
            .then_some((name, folder))
        })
        .collect();
    found.sort();
    found
}

fn overlay_names(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .flatten()
                .filter(|entry| is_fsuae_overlay(&entry.path()))
                .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
                .collect()
        },
    )
}

/// A regular file of floppy size, never through a link: its digest and bytes.
fn read_overlay(path: &Path) -> Option<(String, Vec<u8>)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_OVERLAY_BYTES {
        return None;
    }
    let bytes = read_no_follow(path).ok()?;
    Some((hex(&Sha256::digest(&bytes)), bytes))
}

fn known_format(bytes: &[u8]) -> bool {
    FORMATS.iter().any(|magic| bytes.starts_with(*magic))
}

fn same_format(a: &[u8], b: &[u8]) -> bool {
    known_format(a) && known_format(b) && a.get(..8) == b.get(..8)
}

fn kept_path(folder: &Path, disk: &str, sha256: &str) -> PathBuf {
    folder
        .join(KEPT)
        .join(format!("{}-{disk}", &sha256[..16.min(sha256.len())]))
}

/// Keeps a copy once. A copy already kept under this name counts only when it
/// is a regular file, read without following links, whose whole SHA-256 is
/// `sha256`; anything else (truncated, modified, a link, a folder) is left as
/// it is and the replacement that needed the backup is refused, so the last
/// intact copy is never overwritten.
fn keep(folder: &Path, disk: &str, sha256: &str, bytes: &[u8]) -> Result<(), String> {
    let path = kept_path(folder, disk, sha256);
    if std::fs::symlink_metadata(&path).is_ok() {
        return if kept_copy_verifies(&path, sha256) {
            Ok(())
        } else {
            Err(format!(
                "A backup of the disk progress for {disk} failed its check (damaged, or changed outside EmuWiz): {}. EmuWiz will not replace the progress without a good backup, so nothing was changed. In Game details, choose \"Set the damaged backup aside and continue\", then press Play again.",
                path.display()
            ))
        };
    }
    create_private_folder(&folder.join(KEPT))?;
    super::game_working_copy::create_whole(&path, bytes)
        .map_err(|error| format!("A copy of the disk progress could not be kept: {error}"))?;
    if kept_copy_verifies(&path, sha256) {
        Ok(())
    } else {
        Err(format!(
            "The new backup of the disk progress for {disk} did not read back correctly: {}; nothing was replaced.",
            path.display()
        ))
    }
}

fn kept_copy_verifies(path: &Path, sha256: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
        && read_no_follow(path).is_ok_and(|bytes| hex(&Sha256::digest(&bytes)) == sha256)
}

/// A `kept/` entry is named `<first 16 hex of its SHA-256>-<disk>`.
fn kept_entry_verifies(path: &Path, name: &str) -> bool {
    let Some((prefix, _)) = name.split_once('-') else {
        return false;
    };
    prefix.len() == 16
        && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
        && read_no_follow(path).is_ok_and(|bytes| hex(&Sha256::digest(&bytes)).starts_with(prefix))
}

#[cfg(target_os = "linux")]
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both are valid NUL-terminated paths for the duration of the call.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn rename_no_replace(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("setting a backup aside needs Linux"))
}

fn write_canonical(folder: &Path, disk: &str, bytes: &[u8]) -> Result<(), String> {
    create_private_folder(folder)?;
    super::game_working_copy::replace_whole(&folder.join(disk), bytes)
        .map_err(|error| format!("The disk progress could not be saved: {error}"))
}

fn read_record(folder: &Path) -> Result<Record, String> {
    match read_no_follow(&folder.join(RECORD)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("The disk progress record could not be read: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Record {
            format_version: 1,
            ..Record::default()
        }),
        Err(error) => Err(format!(
            "The disk progress record could not be read: {error}"
        )),
    }
}

fn write_record(folder: &Path, record: &Record) -> Result<(), String> {
    create_private_folder(folder)?;
    let text = serde_json::to_vec_pretty(record).map_err(|error| error.to_string())?;
    super::game_working_copy::replace_whole(&folder.join(RECORD), &text)
        .map_err(|error| format!("The disk progress record could not be saved: {error}"))
}

fn read_no_follow(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_OVERLAY_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_OVERLAY_BYTES {
        return Err(std::io::Error::other("larger than a floppy overlay"));
    }
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
#[path = "fsuae_disk_progress_tests.rs"]
mod tests;
