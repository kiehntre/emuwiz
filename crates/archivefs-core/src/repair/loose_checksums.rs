//! Checksums of loose files that no catalogue check has read, kept so that
//! [`super::archive_loose_scan`] can match them with zips. They choose pairs and
//! are never part of a verdict. Reads game files; writes only its own record in
//! EmuWiz's data folder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::identity_source::hashing::{HashRefusal, LocalHashCache, hash_file};
use crate::identity_source::verification::VerificationStore;
use crate::job_progress::ProgressReporter;
use crate::safe_read::TrustedRoots;

use super::archive_loose_scan::ArchiveLooseCandidate;
use super::duplicate_storage::{StorageClass, StorageMap};

/// Finished checksums are written at least this often, so a crash loses little.
const SAVE_EVERY: Duration = Duration::from_secs(30);

/// The kept checksums, in EmuWiz's data folder.
pub fn default_store() -> Result<VerificationStore, String> {
    crate::app_dirs::data_path("loose-checksums")
        .map(VerificationStore::in_directory)
        .map_err(|error| error.to_string())
}

/// Adds the kept checksum of every candidate that has no usable saved one and
/// is still the file it was made of.
pub fn fill_in_saved(files: &mut [ArchiveLooseCandidate], store: &VerificationStore) {
    // Loading drops what no longer describes its file.
    let kept = store.load();
    let by_path: HashMap<&Path, (u64, &str)> = kept
        .sorted()
        .into_iter()
        .map(|entry| {
            let print = &entry.fingerprint;
            let known = (print.size_bytes, entry.crc32.as_str());
            (print.path.as_path(), known)
        })
        .collect();
    for file in files {
        if let Some((size, crc32)) = by_path.get(file.path.as_path())
            && file.saved_crc32(*size).is_none()
        {
            file.saved = Some((*size, (*crc32).to_string()));
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChecksumReport {
    pub calculated: usize,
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
    store: &VerificationStore,
    cancel: &AtomicBool,
    progress: &mut ProgressReporter<'_>,
) -> Result<ChecksumReport, String> {
    calculate_with_maps(&mut StorageMap::load, files, store, cancel, progress)
}

fn calculate_with_maps(
    map_now: &mut dyn FnMut() -> StorageMap,
    files: &[PathBuf],
    store: &VerificationStore,
    cancel: &AtomicBool,
    progress: &mut ProgressReporter<'_>,
) -> Result<ChecksumReport, String> {
    let mut report = ChecksumReport::default();
    let mut kept = store.load();
    let mut unsaved = false;
    let mut saved_at = Instant::now();
    progress.phase("Calculating checksums", "files", Some(files.len() as u64));
    for (position, path) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.stopped = true;
            break;
        }
        progress.tick(position as u64);
        match map_now().observe(path) {
            Ok(storage) if storage.class == StorageClass::Local => {}
            Ok(_) => {
                report.left_alone += 1;
                continue;
            }
            Err(super::duplicate_storage::StorageRefusal::NotRegular)
            | Err(super::duplicate_storage::StorageRefusal::Unreadable(_)) => {
                report.unreadable += 1;
                continue;
            }
            Err(_) => {
                report.left_alone += 1;
                continue;
            }
        }
        match hash_file(path, &TrustedRoots::none(), Some(cancel)) {
            Ok(hashes) => {
                kept.insert(hashes);
                unsaved = true;
                report.calculated += 1;
            }
            Err(HashRefusal::Cancelled) => {
                report.stopped = true;
                break;
            }
            Err(_) => report.unreadable += 1,
        }
        if unsaved && saved_at.elapsed() >= SAVE_EVERY {
            save(store, &kept)?;
            unsaved = false;
            saved_at = Instant::now();
        }
    }
    if unsaved {
        save(store, &kept)?;
    }
    Ok(report)
}

fn save(store: &VerificationStore, kept: &LocalHashCache) -> Result<(), String> {
    store
        .save("local", kept)
        .map(|_| ())
        .map_err(|error| error.detail())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Bench {
        _dir: tempfile::TempDir,
        root: PathBuf,
        store: VerificationStore,
    }

    fn bench() -> Bench {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let store = VerificationStore::in_directory(root.join("kept"));
        Bench {
            _dir: dir,
            root,
            store,
        }
    }

    fn file(bench: &Bench, name: &str, bytes: &[u8]) -> PathBuf {
        let path = bench.root.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn run(bench: &Bench, files: &[PathBuf], cancel: bool) -> ChecksumReport {
        let mut sink = |_| {};
        let cancel = AtomicBool::new(cancel);
        let mut progress = ProgressReporter::new(&mut sink);
        calculate_missing(files, &bench.store, &cancel, &mut progress).unwrap()
    }

    fn candidate(path: &Path, saved: Option<(u64, &str)>) -> ArchiveLooseCandidate {
        ArchiveLooseCandidate {
            path: path.to_path_buf(),
            system: None,
            saved: saved.map(|(size, crc32)| (size, crc32.to_string())),
        }
    }

    #[test]
    fn a_checksum_is_kept_for_later_and_dropped_when_its_file_changes() {
        let bench = bench();
        let path = file(&bench, "a.md", b"123456789");
        let report = run(&bench, std::slice::from_ref(&path), false);
        assert_eq!((report.calculated, report.stopped), (1, false));
        assert_eq!(std::fs::read(&path).unwrap(), b"123456789");

        let mut files = [candidate(&path, None)];
        fill_in_saved(&mut files, &bench.store);
        assert_eq!(files[0].saved, Some((9, "cbf43926".to_string())));

        std::fs::write(&path, b"1234567890").unwrap();
        let mut files = [candidate(&path, None)];
        fill_in_saved(&mut files, &bench.store);
        assert_eq!(files[0].saved, None);
    }

    #[test]
    fn a_usable_saved_checksum_is_not_replaced() {
        let bench = bench();
        let path = file(&bench, "a.md", b"123456789");
        run(&bench, std::slice::from_ref(&path), false);
        let mut files = [
            candidate(&path, Some((9, "00000001"))),
            candidate(&path, Some((8, "00000001"))),
        ];
        fill_in_saved(&mut files, &bench.store);
        assert_eq!(files[0].saved, Some((9, "00000001".to_string())));
        assert_eq!(files[1].saved, Some((9, "cbf43926".to_string())));
    }

    #[test]
    fn remote_linked_and_missing_files_are_never_opened() {
        let bench = bench();
        let path = file(&bench, "a.md", b"123456789");
        let link = bench.root.join("link.md");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let gone = bench.root.join("gone.md");
        let report = run(&bench, &[link, gone], false);
        assert_eq!(report.calculated, 0);
        assert_eq!(report.left_alone + report.unreadable, 2);

        for kind in ["fuse.ratarmount", "nfs4"] {
            let table = format!("21 1 0:40 / {} rw - {kind} x rw\n", bench.root.display());
            let mut sink = |_| {};
            let report = calculate_with_maps(
                &mut || StorageMap::from_mountinfo(&table),
                std::slice::from_ref(&path),
                &bench.store,
                &AtomicBool::new(false),
                &mut ProgressReporter::new(&mut sink),
            )
            .unwrap();
            assert_eq!((report.calculated, report.left_alone), (0, 1), "{kind}");
        }
        assert!(bench.store.load().is_empty());
    }

    #[test]
    fn a_stopped_run_keeps_what_it_finished() {
        let bench = bench();
        let files = [file(&bench, "a.md", b"one"), file(&bench, "b.md", b"two")];
        assert!(run(&bench, &files, true).stopped);
        assert!(bench.store.load().is_empty());

        let cancel = AtomicBool::new(false);
        let mut looks = 0;
        let mut sink = |_| {};
        let report = calculate_with_maps(
            &mut || {
                looks += 1;
                if looks == 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
                StorageMap::load()
            },
            &files,
            &bench.store,
            &cancel,
            &mut ProgressReporter::new(&mut sink),
        )
        .unwrap();
        assert!(report.stopped);
        assert_eq!(report.calculated, 1);
        assert_eq!(bench.store.load().len(), 1);
    }
}
