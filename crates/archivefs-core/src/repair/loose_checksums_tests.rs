use std::path::Path;

use super::*;

struct Bench {
    _dir: tempfile::TempDir,
    root: PathBuf,
    record: ChecksumRecord,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let record = ChecksumRecord::at(root.join("kept/record.json"));
        Self {
            _dir: dir,
            root,
            record,
        }
    }
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
    fn run(&self, files: &[PathBuf]) -> ChecksumReport {
        self.run_maps(&mut StorageMap::load, files, &AtomicBool::new(false))
    }
    fn run_maps(
        &self,
        maps: &mut dyn FnMut() -> StorageMap,
        files: &[PathBuf],
        cancel: &AtomicBool,
    ) -> ChecksumReport {
        let mut sink = |_| {};
        let mut progress = ProgressReporter::new(&mut sink);
        calculate_with_maps(maps, files, &self.record, cancel, &mut progress).unwrap()
    }
    fn saved(&self, path: &Path, saved: Option<(u64, &str)>) -> Option<(u64, String)> {
        let mut files = [ArchiveLooseCandidate {
            path: path.to_path_buf(),
            system: None,
            saved: saved.map(|(size, crc32)| (size, crc32.to_string())),
        }];
        fill_in_saved(&mut files, &self.record, &AtomicBool::new(false));
        files[0].saved.clone()
    }
}

#[test]
fn a_checksum_is_kept_for_later_and_not_used_once_its_file_changes() {
    let bench = Bench::new();
    let path = bench.file("a.md", b"123456789");
    assert_eq!(bench.run(std::slice::from_ref(&path)).calculated, 1);
    assert_eq!(std::fs::read(&path).unwrap(), b"123456789");
    assert_eq!(bench.saved(&path, None), Some((9, "cbf43926".into())));
    std::fs::write(&path, b"1234567890").unwrap();
    assert_eq!(bench.saved(&path, None), None);
}

#[test]
fn a_usable_saved_checksum_is_not_replaced() {
    let bench = Bench::new();
    let path = bench.file("a.md", b"123456789");
    bench.run(std::slice::from_ref(&path));
    let usable = Some((9, "00000001"));
    assert_eq!(bench.saved(&path, usable), Some((9, "00000001".into())));
    let other_size = Some((8, "00000001"));
    assert_eq!(bench.saved(&path, other_size), Some((9, "cbf43926".into())));
}

#[test]
fn a_second_run_reads_nothing_again_and_a_changed_file_only() {
    let bench = Bench::new();
    let files = [bench.file("a.md", b"one"), bench.file("b.md", b"two")];
    assert_eq!(bench.run(&files).calculated, 2);
    let again = bench.run(&files);
    assert_eq!((again.calculated, again.already_kept), (0, 2));
    std::fs::write(&files[0], b"three").unwrap();
    let again = bench.run(&files);
    assert_eq!((again.calculated, again.already_kept), (1, 1));
}

#[test]
fn a_file_that_cannot_be_seen_keeps_its_checksum() {
    let bench = Bench::new();
    let (away, here) = (bench.file("a.md", b"one"), bench.file("b.md", b"two"));
    bench.run(std::slice::from_ref(&away));
    let parked = bench.root.join("parked");
    std::fs::rename(&away, &parked).unwrap();
    bench.run(std::slice::from_ref(&here));
    assert_eq!(bench.saved(&away, None), None, "not used while unseen");
    assert!(bench.record.load().unwrap().contains_key(&away));
}

#[test]
fn another_disk_number_alone_is_no_change() {
    let bench = Bench::new();
    let path = bench.file("a.md", b"123456789");
    bench.run(std::slice::from_ref(&path));
    let mut kept = bench.record.load().unwrap();
    let object = kept.get_mut(&path).unwrap().fingerprint.object.as_mut();
    object.unwrap().device += 1;
    bench.record.add(&kept, LOCK_WAIT).unwrap();
    assert!(bench.saved(&path, None).is_some());
    let object = kept.get_mut(&path).unwrap().fingerprint.object.as_mut();
    object.unwrap().inode += 1;
    bench.record.add(&kept, LOCK_WAIT).unwrap();
    assert!(bench.saved(&path, None).is_none());
}

#[test]
fn two_writers_keep_each_others_work() {
    let bench = Bench::new();
    let (a, b) = (bench.file("a.md", b"one"), bench.file("b.md", b"two"));
    // The first run is still going when the second one starts and ends.
    let mut looks = 0;
    let other = [b.clone()];
    bench.run_maps(
        &mut || {
            looks += 1;
            if looks == 1 {
                bench.run(&other);
            }
            StorageMap::load()
        },
        std::slice::from_ref(&a),
        &AtomicBool::new(false),
    );
    assert!(bench.saved(&a, None).is_some() && bench.saved(&b, None).is_some());
}

#[test]
fn a_record_of_a_newer_version_is_left_as_it_is() {
    let bench = Bench::new();
    let path = bench.file("a.md", b"one");
    std::fs::create_dir_all(bench.root.join("kept")).unwrap();
    let newer = br#"{"format_version":99,"files":[]}"#;
    std::fs::write(&bench.record.path, newer).unwrap();
    let mut sink = |_| {};
    let refused = calculate_missing(
        std::slice::from_ref(&path),
        &bench.record,
        &AtomicBool::new(false),
        &mut ProgressReporter::new(&mut sink),
    );
    assert!(refused.unwrap_err().contains("newer"));
    assert_eq!(std::fs::read(&bench.record.path).unwrap(), newer);
    // A broken one is only worth calculating again.
    std::fs::write(&bench.record.path, b"{").unwrap();
    assert_eq!(bench.run(&[path]).calculated, 1);
}

#[test]
fn many_checksums_are_all_kept() {
    let bench = Bench::new();
    let print = FileFingerprint::observe(&bench.file("a.md", b"one")).unwrap();
    let many = |from: usize| -> BTreeMap<PathBuf, Kept> {
        (from..from + 20_000)
            .map(|n| {
                let path = PathBuf::from(format!("/games/{n:06}.md"));
                let fingerprint = FileFingerprint {
                    path: path.clone(),
                    ..print.clone()
                };
                let crc32 = "00000000".to_string();
                (path, Kept { fingerprint, crc32 })
            })
            .collect()
    };
    bench.record.add(&many(20_000), LOCK_WAIT).unwrap();
    bench.record.add(&many(0), LOCK_WAIT).unwrap();
    assert_eq!(bench.record.load().unwrap().len(), 40_000);
}

#[test]
fn remote_linked_and_missing_files_are_never_opened() {
    let bench = Bench::new();
    let path = bench.file("a.md", b"123456789");
    let link = bench.root.join("link.md");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let report = bench.run(&[link, bench.root.join("gone.md")]);
    assert_eq!(report.calculated, 0);
    assert_eq!((report.left_alone, report.unreadable), (1, 1));
    for kind in ["fuse.ratarmount", "nfs4"] {
        let table = format!("21 1 0:40 / {} rw - {kind} x rw\n", bench.root.display());
        // Mounted over the folder after the first file was read.
        let second = bench.file(&format!("{kind}.md"), b"two");
        let first = bench.file(&format!("{kind}-first.md"), b"one");
        let mut looks = 0;
        let report = bench.run_maps(
            &mut || {
                looks += 1;
                match looks > 1 {
                    true => StorageMap::from_mountinfo(&table),
                    false => StorageMap::load(),
                }
            },
            &[first, second],
            &AtomicBool::new(false),
        );
        assert_eq!((report.calculated, report.left_alone), (1, 1), "{kind}");
    }
}

#[test]
fn a_stopped_run_keeps_what_it_finished() {
    let bench = Bench::new();
    let files = [bench.file("a.md", b"one"), bench.file("b.md", b"two")];
    let cancel = AtomicBool::new(false);
    let mut looks = 0;
    let report = bench.run_maps(
        &mut || {
            looks += 1;
            if looks == 2 {
                cancel.store(true, Ordering::Relaxed);
            }
            StorageMap::load()
        },
        &files,
        &cancel,
    );
    assert_eq!((report.stopped, report.calculated), (true, 1));
    let again = bench.run(&files);
    assert_eq!((again.calculated, again.already_kept), (1, 1));
}

#[test]
fn a_record_that_cannot_be_read_is_never_replaced() {
    let bench = Bench::new();
    let path = bench.file("a.md", b"one");
    std::fs::create_dir_all(bench.record.path.join("inside")).unwrap();
    let mut sink = |_| {};
    let refused = calculate_missing(
        std::slice::from_ref(&path),
        &bench.record,
        &AtomicBool::new(false),
        &mut ProgressReporter::new(&mut sink),
    );
    assert!(refused.unwrap_err().contains("could not be read"));
    assert!(bench.record.path.join("inside").is_dir());
    assert_eq!(bench.saved(&path, None), None);
}

#[test]
fn a_record_another_program_is_writing_is_waited_for_and_not_overwritten() {
    let bench = Bench::new();
    let path = bench.file("a.md", b"one");
    bench.run(std::slice::from_ref(&path));
    let before = std::fs::read(&bench.record.path).unwrap();
    let lock = File::open(bench.record.path.with_extension("lock")).unwrap();
    lock.lock().unwrap();
    let refused = bench.record.add(&BTreeMap::new(), Duration::ZERO);
    assert!(refused.unwrap_err().contains("another EmuWiz"));
    assert_eq!(std::fs::read(&bench.record.path).unwrap(), before);
    drop(lock);
    bench.record.add(&BTreeMap::new(), Duration::ZERO).unwrap();
}
