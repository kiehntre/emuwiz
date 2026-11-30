use super::*;
use crate::repair::archive_loose_duplicate::NameAgreement;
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
            system: system.into(),
            saved_crc32: None,
        });
        path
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
    let (zips, files) = report.potential_bytes();
    assert!(zips > 0 && files > 0);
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
        assert_eq!(report.potential_bytes(), (0, 0), "{name}");
    }
}

#[test]
fn same_size_files_with_other_contents_are_not_matches() {
    let mut bench = Bench::new();
    bench.zip("Game (USA).zip", &[("Game (USA).md", ROM)]);
    let mut other = ROM.to_vec();
    other[3] ^= 1;
    bench.add("Game (USA).md", "Mega Drive", &other);
    let report = bench.scan();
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
    bench.files[1].saved_crc32 = Some(crc.clone());
    let report = bench.scan();
    assert!(report.matches.is_empty(), "the saved hash is wrong");
    assert_eq!(report.undecided.len(), 1);
    assert_eq!(report.loose_hashed, 0);
    assert_eq!(report.potential_bytes(), (0, 0));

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
        system: "Mega Drive".into(),
        saved_crc32: None,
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
    let mut sink = |_| {};
    let report = scan_with_map(
        &StorageMap::from_mountinfo(""),
        &bench.files,
        &AtomicBool::new(false),
        &mut ProgressReporter::new(&mut sink),
    )
    .unwrap();
    assert_eq!(report.left_alone, 2);
    assert_eq!(report.zips_examined + report.loose_examined, 0);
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
    assert_eq!(report.potential_bytes().1, allocated);
}
