//! Checksums of loose files that no catalogue check has read, kept so that
//! [`super::archive_loose_scan`] can match them with zips. They choose pairs and
//! are never part of a verdict. Reads game files; writes only its own record in
//! EmuWiz's data folder.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::identity_source::hashing::{FileFingerprint, HashRefusal, hash_file};
use crate::job_progress::ProgressReporter;
use crate::safe_read::TrustedRoots;

use super::archive_loose_scan::ArchiveLooseCandidate;
use super::duplicate_storage::{StorageClass, StorageMap, StorageRefusal};

/// Finished checksums are written at least this often, so a crash loses little.
const SAVE_EVERY: Duration = Duration::from_secs(30);
/// How long the last write waits for another EmuWiz that is writing.
const LOCK_WAIT: Duration = Duration::from_secs(10);
const FORMAT_VERSION: u32 = 1;

static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    fingerprint: FileFingerprint,
    crc32: String,
}

impl Kept {
    /// Whether the file on disk is still the one that was read. Looks at nothing
    /// outside this computer's own disks. The disk's number is left out: it can
    /// change when the computer restarts, and all this decides is which pairs
    /// are compared.
    fn describes_file_now(&self, map: &StorageMap) -> bool {
        let path = &self.fingerprint.path;
        if map.class_of(path) != StorageClass::Local || map.observe(path).is_err() {
            return false;
        }
        let without_disk = |print: &FileFingerprint| {
            let mut print = print.clone();
            let object = print.object.as_mut()?;
            object.device = 0;
            Some(print)
        };
        FileFingerprint::observe(path).is_some_and(|now| {
            without_disk(&now).is_some_and(|now| Some(now) == without_disk(&self.fingerprint))
        })
    }
}

#[derive(Serialize, Deserialize)]
struct OnDisk {
    format_version: u32,
    files: Vec<Kept>,
}

/// The kept checksums. An entry is never dropped because its file cannot be
/// seen: the drive may only be unplugged.
#[derive(Debug, Clone)]
pub struct ChecksumRecord {
    path: PathBuf,
}

impl ChecksumRecord {
    /// The record in EmuWiz's data folder.
    pub fn default_place() -> Result<Self, String> {
        crate::app_dirs::data_path("loose-checksums.json")
            .map(Self::at)
            .map_err(|error| error.to_string())
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    /// What is kept; nothing when there is no record or it is broken, because
    /// every entry can be calculated again. One that cannot be read, or that a
    /// newer EmuWiz wrote, is an error: it must not be replaced.
    fn load(&self) -> Result<BTreeMap<PathBuf, Kept>, String> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(error) => return Err(format!("the kept checksums could not be read: {error}")),
        };
        #[derive(Deserialize)]
        struct Version {
            format_version: u32,
        }
        if serde_json::from_slice::<Version>(&bytes)
            .is_ok_and(|record| record.format_version > FORMAT_VERSION)
        {
            return Err("the kept checksums were written by a newer EmuWiz".to_string());
        }
        let files = serde_json::from_slice::<OnDisk>(&bytes).map_or(Vec::new(), |r| r.files);
        Ok(files
            .into_iter()
            .map(|kept| (kept.fingerprint.path.clone(), kept))
            .collect())
    }

    /// Adds `new` to what is on disk at that moment, so that another EmuWiz that
    /// wrote meanwhile loses nothing.
    fn add(&self, new: &BTreeMap<PathBuf, Kept>, wait: Duration) -> Result<(), String> {
        let failed = |error: std::io::Error| format!("the checksums could not be kept: {error}");
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(self.path.with_extension("lock"))
            .map_err(failed)?;
        let started = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if started.elapsed() < wait => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err("the checksums could not be kept: another EmuWiz is writing".into());
                }
                Err(TryLockError::Error(error)) => return Err(failed(error)),
            }
        }
        let mut all = self.load()?;
        all.extend(new.iter().map(|(path, kept)| (path.clone(), kept.clone())));
        let bytes = serde_json::to_vec(&OnDisk {
            format_version: FORMAT_VERSION,
            files: all.into_values().collect(),
        })
        .map_err(|error| format!("the checksums could not be kept: {error}"))?;
        let temporary = self.path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let write = || -> std::io::Result<()> {
            let mut file: File = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::rename(&temporary, &self.path)
        };
        write().map_err(|error| {
            let _ = std::fs::remove_file(&temporary);
            failed(error)
        })
    }
}

/// Adds the kept checksum of every candidate that has no usable saved one and
/// is still the file it was made of. Stops early when cancelled.
pub fn fill_in_saved(
    files: &mut [ArchiveLooseCandidate],
    record: &ChecksumRecord,
    cancel: &AtomicBool,
) {
    let Ok(kept) = record.load() else {
        return;
    };
    if kept.is_empty() {
        return;
    }
    let map = StorageMap::load();
    for file in files {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Some(known) = kept.get(&file.path) else {
            continue;
        };
        let size = known.fingerprint.size_bytes;
        if file.saved_crc32(size).is_none() && known.describes_file_now(&map) {
            file.saved = Some((size, known.crc32.clone()));
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChecksumReport {
    pub calculated: usize,
    /// Kept by an earlier run and still current: not read again.
    pub already_kept: usize,
    /// Not on a disk of this computer, or a link: never opened.
    pub left_alone: usize,
    /// Missing, changed, too large or unreadable.
    pub unreadable: usize,
    /// Stopped early; what was finished is kept.
    pub stopped: bool,
}

/// Reads `files` completely and keeps their checksums. Only files on a disk of
/// this computer are opened, and each is looked at again just before.
pub fn calculate_missing(
    files: &[PathBuf],
    record: &ChecksumRecord,
    cancel: &AtomicBool,
    progress: &mut ProgressReporter<'_>,
) -> Result<ChecksumReport, String> {
    let mut map_now = StorageMap::load;
    calculate_with_maps(&mut map_now, files, record, cancel, progress)
}

fn calculate_with_maps(
    map_now: &mut dyn FnMut() -> StorageMap,
    files: &[PathBuf],
    record: &ChecksumRecord,
    cancel: &AtomicBool,
    progress: &mut ProgressReporter<'_>,
) -> Result<ChecksumReport, String> {
    let mut report = ChecksumReport::default();
    let before = record.load()?;
    // Found out now, not after hours of reading.
    record.add(&BTreeMap::new(), LOCK_WAIT)?;
    let mut new = BTreeMap::new();
    let mut saved_at = Instant::now();
    progress.phase("Calculating checksums", "files", Some(files.len() as u64));
    for (position, path) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.stopped = true;
            break;
        }
        progress.tick(position as u64);
        let map = map_now();
        match map.observe(path) {
            Ok(storage) if storage.class == StorageClass::Local => {}
            Err(StorageRefusal::NotRegular | StorageRefusal::Unreadable(_)) => {
                report.unreadable += 1;
                continue;
            }
            _ => {
                report.left_alone += 1;
                continue;
            }
        }
        if before
            .get(path)
            .is_some_and(|kept| kept.describes_file_now(&map))
        {
            report.already_kept += 1;
            continue;
        }
        // A path that is not text cannot be written to the record.
        if path.to_str().is_none() {
            report.unreadable += 1;
            continue;
        }
        match hash_file(path, &TrustedRoots::none(), Some(cancel)) {
            Ok(hashes) => {
                let kept = Kept {
                    fingerprint: hashes.fingerprint,
                    crc32: hashes.crc32,
                };
                new.insert(path.clone(), kept);
                report.calculated += 1;
            }
            Err(HashRefusal::Cancelled) => {
                report.stopped = true;
                break;
            }
            Err(_) => report.unreadable += 1,
        }
        if saved_at.elapsed() >= SAVE_EVERY && !new.is_empty() {
            // One that fails is made up for by the next.
            let _ = record.add(&new, Duration::ZERO);
            saved_at = Instant::now();
        }
    }
    if !new.is_empty() {
        record.add(&new, LOCK_WAIT)?;
    }
    Ok(report)
}

#[cfg(test)]
#[path = "loose_checksums_tests.rs"]
mod tests;
