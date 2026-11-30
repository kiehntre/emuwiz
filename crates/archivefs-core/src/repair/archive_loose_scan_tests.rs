use super::*;
use std::io::Write;
use zip::write::SimpleFileOptions;

const ROM: &[u8] = b"SEGA MEGA DRIVE synthetic rom bytes 0123456789";

struct Bench {
    _dir: tempfile::TempDir,
    root: PathBuf,
    files: Vec<ArchiveLooseCandidate>,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self {
            _dir: dir,
            root,
            files: Vec::new(),
        }
    }
    fn add(&mut self, name: &str, system: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        std::fs::write(&path, bytes).unwrap();
        self.files.push(ArchiveLooseCandidate {
            path: path.clone(),
            system: Some(system.into()),
            saved: Some((
                bytes.len() as u64,
                crate::identity_source::hashing::Crc32::of(bytes),
            )),
        });
        path
    }
    /// A file no catalogue check has read yet.
    fn add_unsaved(&mut self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.add(name, "Mega Drive", bytes);
        self.files.last_mut().unwrap().saved = None;
        path
    }
    fn discovered(&self) -> (Vec<(String, String)>, ArchiveLooseScanReport) {
        let mut sink = |_| {};
        let (pairs, report) = discover(
            &mut StorageMap::load,
            &self.files,
            &AtomicBool::new(false),
            &mut ProgressReporter::new(&mut sink),
        )
        .unwrap();
        let name = |l: &Listed| {
            l.candidate
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        (
            pairs.iter().map(|(z, f)| (name(z), name(f))).collect(),
            report,
        )
    }
    fn zip(&mut self, name: &str, members: &[(&str, &[u8])]) -> PathBuf {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (member, bytes) in members {
            writer
                .start_file(*member, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        let bytes = writer.finish().unwrap().into_inner();
        self.add(name, "Mega Drive", &bytes)
    }
    fn scan(&self) -> ArchiveLooseScanReport {
        let mut sink = |_| {};
        scan_archive_loose_copies(
            &self.files,
            &AtomicBool::new(false),
            &mut ProgressReporter::new(&mut sink),
        )
        .unwrap()
    }
}

#[test]
fn a_zip_and_its_loose_game_are_found_and_counted_one_way_or_the_other() {
    let mut bench = Bench::new();
    let zip = bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    let loose = bench.add("Game (USA).md", "Mega Drive", ROM);
    bench.add("Other (USA).md", "Mega Drive", &[7; 46]);
    let before = std::fs::read(&zip).unwrap();

    let report = bench.scan();
    let [found] = report.matches.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(found.result.pair.archive.path, zip);
    assert_eq!(found.result.pair.loose.path, loose);
    assert_eq!(found.result.names, NameAgreement::SameName);
    assert!(found.is_potentially_redundant());
    assert_eq!(report.zips_examined, 1);
    assert_eq!(report.compared, 1);
    let (zips, files) = report.potential_bytes(None);
    assert!(zips > 0 && files > 0);
    assert_eq!(report.potential_bytes(Some("Mega Drive")), (zips, files));
    assert_eq!(report.potential_bytes(Some("Game Boy")), (0, 0));
    assert_eq!(std::fs::read(&zip).unwrap(), before);
    assert_eq!(std::fs::read(&loose).unwrap(), ROM);
}

#[test]
fn another_label_title_or_system_is_shown_but_never_counted() {
    for (name, system) in [
        ("Game (Europe).md", "Mega Drive"),
        ("Another Game (USA).md", "Mega Drive"),
        ("Game (USA).md", "Master System"),
    ] {
        let mut bench = Bench::new();
        bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
        bench.add(name, system, ROM);
        let report = bench.scan();
        assert_eq!(report.matches.len(), 1, "{name}");
        assert!(!report.matches[0].is_potentially_redundant(), "{name}");
        assert_eq!(report.potential_bytes(None), (0, 0), "{name}");
    }
}

#[test]
fn same_size_files_with_other_contents_are_not_matches() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    let mut other = ROM.to_vec();
    other[3] ^= 1;
    bench.add_unsaved("Game (USA).md", &other);
    let report = bench.scan();
    assert_eq!(report.loose_hashed, 1);
    assert!(report.matches.is_empty() && report.undecided.is_empty());
    assert_eq!(report.compared, 0);
}

#[test]
fn a_saved_hash_only_chooses_pairs_and_never_proves_one() {
    let crc = crate::identity_source::hashing::Crc32::of(ROM);
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    let mut other = ROM.to_vec();
    other[3] ^= 1;
    bench.add("Game (USA).md", "Mega Drive", &other);
    bench.files[1].saved = Some((ROM.len() as u64, crc));
    let report = bench.scan();
    assert!(report.matches.is_empty(), "the saved hash is wrong");
    assert_eq!(report.undecided.len(), 1);
    assert_eq!(report.loose_hashed, 0);
    assert_eq!(report.potential_bytes(None), (0, 0));

    std::fs::write(&bench.files[1].path, ROM).unwrap();
    assert_eq!(bench.scan().matches.len(), 1);
}

#[test]
fn zips_with_more_than_one_file_and_broken_zips_are_left_out() {
    let mut bench = Bench::new();
    bench.zip(
        "Game (USA).zip",
        &[("Game (USA).md", ROM), ("readme.txt", b"hello")],
    );
    bench.add(
        "Broken (USA).zip",
        "Mega Drive",
        b"not a zip at all, really",
    );
    bench.add("Game (USA).md", "Mega Drive", ROM);
    let report = bench.scan();
    assert!(report.matches.is_empty());
    assert_eq!(report.zips_with_other_contents, 1);
    assert_eq!(report.unreadable, 1);
    assert_eq!(report.loose_hashed, 0, "no zip asked for it");
}

#[test]
fn disc_files_and_links_are_not_compared() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).iso", ROM)]);
    bench.add("Game (USA).iso", "PlayStation", ROM);
    let target = bench.root.join("real.md");
    std::fs::write(&target, ROM).unwrap();
    let link = bench.root.join("Game (USA).md");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    bench.files.push(ArchiveLooseCandidate {
        path: link,
        system: Some("Mega Drive".into()),
        saved: None,
    });
    let report = bench.scan();
    assert!(report.matches.is_empty());
    assert_eq!(report.left_alone, 1);
}

#[test]
fn files_on_storage_that_is_not_this_computer_are_never_opened() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.add("Game (USA).md", "Mega Drive", ROM);
    let root = bench.root.display();
    for table in [
        String::new(),
        format!("21 1 0:40 / {root} rw - fuse.ratarmount x rw\n"),
        format!("21 1 0:40 / {root} rw - nfs4 x rw\n"),
    ] {
        let report = scan_maps(&bench, &mut || StorageMap::from_mountinfo(&table));
        assert_eq!(report.left_alone, 2, "{table}");
        assert_eq!(report.zips_examined + report.loose_examined, 0, "{table}");
    }
}

fn scan_maps(bench: &Bench, maps: &mut dyn FnMut() -> StorageMap) -> ArchiveLooseScanReport {
    let mut sink = |_| {};
    scan_with_maps(
        maps,
        &bench.files,
        &AtomicBool::new(false),
        &mut ProgressReporter::new(&mut sink),
    )
    .unwrap()
}

#[test]
fn a_folder_that_becomes_remote_during_the_check_is_not_read_any_more() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.add_unsaved("Game (USA).md", ROM);
    let remote = format!(
        "21 1 0:40 / {} rw - fuse.ratarmount x rw\n",
        bench.root.display()
    );
    // Local while listed; remote from the first, second or third look on.
    for local_looks in 1..=3 {
        let mut looks = 0;
        let report = scan_maps(&bench, &mut || {
            looks += 1;
            match looks > local_looks {
                true => StorageMap::from_mountinfo(&remote),
                false => StorageMap::load(),
            }
        });
        assert!(report.matches.is_empty(), "{local_looks}");
        assert_eq!(report.compared, 0, "{local_looks}");
        assert_eq!(report.unreadable, 1, "{local_looks}");
        if local_looks < 3 {
            assert_eq!(report.loose_hashed, 0, "{local_looks}");
        }
    }
}

#[test]
fn copies_of_an_unknown_system_are_not_counted() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.add("Game (USA).md", "Mega Drive", ROM);
    for file in &mut bench.files {
        file.system = None;
    }
    let report = bench.scan();
    assert_eq!(report.matches.len(), 1);
    assert_eq!(report.potential_bytes(None), (0, 0));
}

#[test]
fn a_missing_file_is_unreadable_not_remote() {
    let mut bench = Bench::new();
    let gone = bench.add("Game (USA).md", "Mega Drive", ROM);
    std::fs::remove_file(gone).unwrap();
    let report = bench.scan();
    assert_eq!((report.unreadable, report.left_alone), (1, 0));
}

#[test]
fn many_copies_and_empty_files_do_not_multiply_the_work() {
    let mut bench = Bench::new();
    for copy in 0..9 {
        bench.zip(&format!("Game {copy}.zip"), &[("Game.md", ROM)]);
        bench.add(&format!("Game {copy}.md"), "Mega Drive", ROM);
        bench.zip(&format!("Empty {copy}.zip"), &[("Empty.md", b"")]);
        bench.add(&format!("Empty {copy}.md"), "Mega Drive", b"");
    }
    let report = bench.scan();
    assert_eq!(report.compared, MAX_PAIRS_PER_CONTENT);
    assert_eq!(report.too_many_copies, 81 - MAX_PAIRS_PER_CONTENT);
    assert!(report.undecided.is_empty(), "no empty file was compared");
    let same = |m: &&ArchiveLooseMatch| {
        m.result.pair.archive.path.file_stem() == m.result.pair.loose.path.file_stem()
    };
    assert_eq!(
        report.matches.iter().filter(same).count(),
        9,
        "the likely pairs come first"
    );
}

#[test]
fn a_saved_hash_of_another_size_or_shape_is_not_used() {
    for saved in [
        (1, "00000000"),
        (ROM.len() as u64, ""),
        (ROM.len() as u64, "zz"),
    ] {
        let mut bench = Bench::new();
        bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
        bench.add("Game (USA).md", "Mega Drive", ROM);
        bench.files[1].saved = Some((saved.0, saved.1.into()));
        let report = bench.scan();
        assert_eq!(
            (report.matches.len(), report.loose_hashed),
            (1, 1),
            "{saved:?}"
        );
    }
}

#[test]
fn a_check_can_be_stopped_while_it_compares() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.add_unsaved("Game (USA).md", ROM);
    for stop_at in 1..=4 {
        let cancel = AtomicBool::new(false);
        let mut looks = 0;
        let mut sink = |_| {};
        let stopped = scan_with_maps(
            &mut || {
                looks += 1;
                if looks == stop_at {
                    cancel.store(true, Ordering::Relaxed);
                }
                StorageMap::load()
            },
            &bench.files,
            &cancel,
            &mut ProgressReporter::new(&mut sink),
        );
        assert!(stopped.is_err(), "{stop_at}");
    }
}

#[test]
fn a_stopped_check_gives_no_report() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.add("Game (USA).md", "Mega Drive", ROM);
    let mut sink = |_| {};
    let stopped = scan_archive_loose_copies(
        &bench.files,
        &AtomicBool::new(true),
        &mut ProgressReporter::new(&mut sink),
    );
    assert!(stopped.is_err());
}

#[test]
fn one_file_beside_two_zips_is_counted_once() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.zip("Game (USA) (copy).zip", &[("Game (USA).md", ROM)]);
    let loose = bench.add("Game (USA).md", "Mega Drive", ROM);
    let report = bench.scan();
    assert_eq!(report.matches.len(), 2);
    let allocated = std::os::unix::fs::MetadataExt::blocks(&loose.metadata().unwrap()) * 512;
    assert_eq!(report.potential_bytes(None).1, allocated);
}

#[test]
fn discovery_finds_every_saved_checksum_match_without_reading_a_loose_file() {
    let mut bench = Bench::new();
    // Same length, other contents: what a size alone would pair up.
    let rom = |n: u8| [n; 46];
    for n in 0..20 {
        let name = format!("Title {n} (USA)");
        bench.zip(&format!("{name}.zip"), &[(&format!("{name}.md"), &rom(n))]);
        // Every third under another name: the name must not matter.
        let loose = if n % 3 == 0 {
            format!("Renamed {n}")
        } else {
            name
        };
        bench.add(&format!("{loose}.md"), "Mega Drive", &rom(n));
    }
    let (pairs, report) = bench.discovered();
    assert_eq!(
        pairs.len(),
        20,
        "none missed, none of the 380 size-only pairs"
    );
    assert!(pairs.contains(&("Title 3 (USA).zip".into(), "Renamed 3.md".into())));
    assert_eq!((report.loose_hashed, report.no_saved_checksum), (0, 0));
    assert_eq!(report.zips_opened, 20);
    assert_eq!(report.compared, 0, "discovery verifies nothing");
    assert!(report.matches.is_empty());
}

#[test]
fn without_a_saved_checksum_only_the_same_name_and_size_is_read() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.add_unsaved("game (usa).md", ROM);
    bench.add_unsaved("Something else.md", ROM);
    bench.add_unsaved("Another size.md", &[1; 45]);
    let (pairs, report) = bench.discovered();
    assert_eq!(pairs, [("Game (USA).zip".into(), "game (usa).md".into())]);
    assert_eq!((report.loose_hashed, report.no_saved_checksum), (1, 1));
    // Not the one of another size, nor the one the check has just read.
    let [missing] = report.needs_checksum.as_slice() else {
        panic!("{report:?}");
    };
    assert!(missing.ends_with("Something else.md"));
    assert_eq!(report.needs_checksum_bytes, ROM.len() as u64);
    let [missed] = report.unverified.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(missed.why, NotCompared::NoSavedChecksum);
    assert!(missed.loose.ends_with("Something else.md"));
    // It is the same game, and that is exactly what is not claimed.
    let report = bench.scan();
    assert_eq!((report.matches.len(), report.unverified.len()), (1, 1));
}

#[test]
fn a_calculated_checksum_lets_a_renamed_copy_be_verified() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.add_unsaved("Renamed.md", ROM);
    let before = bench.scan();
    assert_eq!((before.matches.len(), before.unverified.len()), (0, 1));
    let kept = tempfile::tempdir().unwrap();
    let record = super::super::loose_checksums::ChecksumRecord::at(kept.path().join("record.json"));
    let mut sink = |_| {};
    let done = super::super::loose_checksums::calculate_missing(
        &before.needs_checksum,
        &record,
        &AtomicBool::new(false),
        &mut ProgressReporter::new(&mut sink),
    )
    .unwrap();
    assert_eq!(done.calculated, 1);
    super::super::loose_checksums::fill_in_saved(
        &mut bench.files,
        &record,
        &AtomicBool::new(false),
    );
    let after = bench.scan();
    assert_eq!((after.matches.len(), after.unverified.len()), (1, 0));
    assert_eq!((after.loose_hashed, after.needs_checksum.len()), (0, 0));
}

#[test]
fn a_file_that_only_shares_a_size_is_listed_without_naming_a_zip() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.add_unsaved("Elsewhere.md", ROM);
    bench.files[1].system = Some("Game Boy".into());
    let report = bench.scan();
    assert_eq!((report.no_saved_checksum, report.unverified.len()), (1, 1));
    assert_eq!(report.unverified[0].archive, None);
}

#[test]
fn a_wrong_saved_checksum_hides_a_match_and_never_makes_one() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    bench.add("Game (USA).md", "Mega Drive", ROM);
    bench.files[1].saved = Some((ROM.len() as u64, "00000001".into()));
    let (pairs, _) = bench.discovered();
    assert!(pairs.is_empty());
    assert!(bench.scan().matches.is_empty());
}

#[test]
fn copies_beyond_the_limit_are_listed_as_unverified() {
    let mut bench = Bench::new();
    for copy in 0..9 {
        bench.zip(&format!("Game {copy}.zip"), &[("Game.md", ROM)]);
        bench.add(&format!("Game {copy}.md"), "Mega Drive", ROM);
    }
    let report = bench.scan();
    assert_eq!(report.unverified.len(), report.too_many_copies);
    assert!(
        report
            .unverified
            .iter()
            .all(|pair| pair.why == NotCompared::TooManyCopies)
    );
}
