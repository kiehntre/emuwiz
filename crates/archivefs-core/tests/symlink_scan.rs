//! Game files reached through symbolic links: a link to a regular file becomes
//! one library row at the link's own path; broken, looping and folder links
//! are reported and never become rows; a game already listed from a source
//! folder, or through another link, is not listed twice.
archivefs_core::install_test_environment!();

use archivefs_core::scan_links::{BrokenLinkCause, LinkOutcome, RemoteVerdict};
use archivefs_core::{ArchiveScanDiscovery, ArchiveScanner, Config};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const LOGO: [u8; 48] = [
    0xCE, 0xED, 0x66, 0x66, 0xCC, 0x0D, 0x00, 0x0B, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0C, 0x00, 0x0D,
    0x00, 0x08, 0x11, 0x1F, 0x88, 0x89, 0x00, 0x0E, 0xDC, 0xCC, 0x6E, 0xE6, 0xDD, 0xDD, 0xD9, 0x99,
    0xBB, 0xBB, 0x67, 0x63, 0x6E, 0x0E, 0xEC, 0xCC, 0xDD, 0xDC, 0x99, 0x9F, 0xBB, 0xB9, 0x33, 0x3E,
];

/// A Game Boy ROM with a valid header, distinct per `tag`.
fn rom(tag: u8) -> Vec<u8> {
    let mut b = vec![0u8; 0x8000];
    b[0x104..0x134].copy_from_slice(&LOGO);
    b[0x134..0x13C].copy_from_slice(b"SYNTH GB");
    b[0x13C] = tag;
    let mut sum = 0u8;
    for byte in &b[0x134..=0x14C] {
        sum = sum.wrapping_sub(*byte).wrapping_sub(1);
    }
    b[0x14D] = sum;
    b[0x200] = tag;
    b
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["source/gb", "elsewhere", "library/gb", "mount"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        Self { _dir: dir, root }
    }

    fn p(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn file(&self, relative: &str, tag: u8) -> PathBuf {
        let path = self.p(relative);
        std::fs::write(&path, rom(tag)).unwrap();
        path
    }

    fn link(&self, relative: &str, target: impl AsRef<Path>) {
        symlink(target, self.p(relative)).unwrap();
    }

    fn config(&self, sources: &[&str]) -> Config {
        let folders: Vec<PathBuf> = sources.iter().map(|s| self.p(s)).collect();
        Config {
            configured_source_roots: Some(folders.clone()),
            source_folders: folders,
            mount_root: self.p("mount"),
            ratarmount_bin: String::new(),
            master_rom_root: None,
        }
    }
}

fn scan(config: &Config) -> ArchiveScanDiscovery {
    ArchiveScanner::new(config)
        .scan_archives_with_summary()
        .unwrap()
}

fn names(discovery: &ArchiveScanDiscovery) -> Vec<String> {
    let mut names: Vec<String> = discovery
        .archives
        .iter()
        .map(|a| a.path.display().to_string())
        .collect();
    names.sort();
    names
}

/// A raw cartridge dump (`.bin`) is told from other `.bin` files by its size
/// and bytes. A link to one kept outside the game folders is read at its real
/// file and listed exactly as a plain copy is; a link to something that is
/// not a cartridge is not listed, and a broken one is reported as broken
/// (owner 2026-12-05: 12 of 12 linked Atari 2600 games were not listed).
#[test]
fn a_linked_cartridge_dump_is_listed_and_identified_like_a_plain_one() {
    let f = Fixture::new();
    std::fs::create_dir_all(f.p("source/atari2600")).unwrap();
    let dump = |tag: u8| {
        let mut bytes = vec![tag; 4096];
        bytes[0] = 0x78;
        bytes
    };
    std::fs::write(f.p("source/atari2600/Plain.bin"), dump(1)).unwrap();
    std::fs::write(f.p("elsewhere/Linked Real.bin"), dump(2)).unwrap();
    f.link(
        "source/atari2600/Linked.bin",
        f.p("elsewhere/Linked Real.bin"),
    );
    // 1,000 bytes is no cartridge size.
    std::fs::write(f.p("elsewhere/notes.bin"), vec![3; 1000]).unwrap();
    f.link("source/atari2600/Notes.bin", f.p("elsewhere/notes.bin"));
    f.link("source/atari2600/Gone.bin", f.p("elsewhere/gone.bin"));

    let discovery = scan(&f.config(&["source"]));
    assert_eq!(
        names(&discovery),
        vec![
            f.p("source/atari2600/Linked.bin").display().to_string(),
            f.p("source/atari2600/Plain.bin").display().to_string(),
        ]
    );
    for row in &discovery.archives {
        assert_eq!(
            row.identity.platform.as_deref(),
            Some("Atari2600"),
            "{}",
            row.path.display()
        );
    }
    assert!(
        discovery.links.iter().any(|d| {
            d.link == f.p("source/atari2600/Gone.bin")
                && matches!(d.outcome, LinkOutcome::Broken { .. })
        }),
        "{:?}",
        discovery.links
    );
    assert_eq!(
        discovery.scan_errors_total, 0,
        "{:?}",
        discovery.scan_errors
    );
}

#[test]
fn a_file_link_to_a_game_outside_the_sources_becomes_one_row_at_the_link_path() {
    let f = Fixture::new();
    let target = f.file("elsewhere/Real Game.gb", 1);
    f.link("source/gb/Real Game.gb", &target);
    // Two hops: link -> link -> file.
    let second = f.file("elsewhere/Second.gb", 2);
    f.link("elsewhere/second-hop", &second);
    f.link("source/gb/Second.gb", f.p("elsewhere/second-hop"));

    let discovery = scan(&f.config(&["source"]));
    assert_eq!(
        names(&discovery),
        vec![
            f.p("source/gb/Real Game.gb").display().to_string(),
            f.p("source/gb/Second.gb").display().to_string(),
        ]
    );
    let row = discovery
        .archives
        .iter()
        .find(|a| a.path.ends_with("Real Game.gb"))
        .unwrap();
    // The row is the link; size and platform come from the target's bytes.
    assert_eq!(row.identity.size_bytes, Some(0x8000));
    assert!(row.identity.platform.is_some(), "{:?}", row.identity);
    assert!(
        std::fs::symlink_metadata(&row.path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let mut targets: Vec<_> = discovery
        .linked_rows
        .iter()
        .map(|r| (r.link.clone(), r.target.clone()))
        .collect();
    targets.sort();
    assert_eq!(
        targets,
        vec![
            (f.p("source/gb/Real Game.gb"), target),
            (f.p("source/gb/Second.gb"), second),
        ]
    );
    assert_eq!(discovery.scan_errors_total, 0);
    assert!(discovery.links.is_empty(), "{:?}", discovery.links);
}

#[test]
fn broken_looping_and_folder_links_are_reported_never_rows_and_never_scan_errors() {
    let f = Fixture::new();
    f.file("source/gb/Plain.gb", 3);
    f.link("source/gb/Gone.gb", f.p("elsewhere/missing/Gone.gb"));
    f.link("source/gb/LoopA.gb", f.p("source/gb/LoopB.gb"));
    f.link("source/gb/LoopB.gb", f.p("source/gb/LoopA.gb"));
    std::fs::create_dir(f.p("elsewhere/folder")).unwrap();
    f.file("elsewhere/folder/Inside.gb", 4);
    f.link("source/gb/folder-link", f.p("elsewhere/folder"));
    // A link back up to the source itself must not be walked.
    f.link("source/gb/up", f.p("source"));

    let discovery = scan(&f.config(&["source"]));
    assert_eq!(
        names(&discovery),
        vec![f.p("source/gb/Plain.gb").display().to_string()]
    );
    assert_eq!(
        discovery.scan_errors_total, 0,
        "{:?}",
        discovery.scan_errors
    );
    let outcomes: Vec<(String, LinkOutcome)> = discovery
        .links
        .iter()
        .map(|d| {
            (
                d.link.file_name().unwrap().to_string_lossy().into_owned(),
                d.outcome.clone(),
            )
        })
        .collect();
    assert_eq!(
        outcomes,
        vec![
            (
                "Gone.gb".into(),
                LinkOutcome::Broken {
                    cause: BrokenLinkCause::TargetMissing
                }
            ),
            (
                "LoopA.gb".into(),
                LinkOutcome::Broken {
                    cause: BrokenLinkCause::Loop
                }
            ),
            (
                "LoopB.gb".into(),
                LinkOutcome::Broken {
                    cause: BrokenLinkCause::Loop
                }
            ),
            (
                "folder-link".into(),
                LinkOutcome::LinkedFolder {
                    target: f.p("elsewhere/folder")
                }
            ),
            (
                "up".into(),
                LinkOutcome::LinkedFolder {
                    target: f.p("source")
                }
            ),
        ]
    );
}

#[test]
fn a_game_listed_from_a_source_or_through_another_link_is_listed_once() {
    let f = Fixture::new();
    // The target is itself in a configured source: one row, from there.
    let listed = f.file("library/gb/Listed.gb", 5);
    f.link("source/gb/Listed.gb", &listed);
    // Two links to one outside target: one row, the smaller link path.
    let shared = f.file("elsewhere/Shared.gb", 6);
    f.link("source/gb/A Shared.gb", &shared);
    f.link("source/gb/B Shared.gb", &shared);

    let discovery = scan(&f.config(&["source", "library"]));
    assert_eq!(
        names(&discovery),
        vec![
            f.p("library/gb/Listed.gb").display().to_string(),
            f.p("source/gb/A Shared.gb").display().to_string(),
        ]
    );
    let folded: Vec<(PathBuf, LinkOutcome)> = discovery
        .links
        .iter()
        .map(|d| (d.link.clone(), d.outcome.clone()))
        .collect();
    assert_eq!(
        folded,
        vec![
            (
                f.p("source/gb/B Shared.gb"),
                LinkOutcome::DuplicateLink {
                    target: shared,
                    kept: f.p("source/gb/A Shared.gb")
                }
            ),
            (
                f.p("source/gb/Listed.gb"),
                LinkOutcome::TargetInSource { target: listed }
            ),
        ]
    );
}

#[test]
fn a_link_is_folded_only_into_a_target_the_scan_actually_listed() {
    let f = Fixture::new();
    // The target is inside a configured source but is a content-addressed
    // object with no game extension, so the scan lists no row there: the link
    // keeps its own row and the game is not lost from the library.
    let unlisted = f.file("library/gb/object-3f9a", 5);
    f.link("source/gb/Hidden.gb", &unlisted);

    let discovery = scan(&f.config(&["source", "library"]));
    assert_eq!(
        names(&discovery),
        vec![f.p("source/gb/Hidden.gb").display().to_string()]
    );
    assert!(
        !discovery
            .links
            .iter()
            .any(|d| matches!(d.outcome, LinkOutcome::TargetInSource { .. })),
        "nothing was listed at the target, so nothing is folded"
    );
}

#[test]
fn a_link_into_an_unchecked_or_failing_remote_mount_is_not_followed() {
    // The resolver is exercised directly with a synthetic mount table in the
    // unit tests; here the scanner-level contract: with a probe that says
    // unavailable, nothing on a remote mount is followed. The fixture lives
    // on a local filesystem, so the probe is never consulted and the local
    // link still resolves.
    let f = Fixture::new();
    let target = f.file("elsewhere/Local.gb", 7);
    f.link("source/gb/Local.gb", &target);
    let config = f.config(&["source"]);
    let discovery = ArchiveScanner::new(&config)
        .with_remote_probe(Box::new(|_| RemoteVerdict::Unavailable))
        .scan_archives_with_summary()
        .unwrap();
    assert_eq!(
        names(&discovery),
        vec![f.p("source/gb/Local.gb").display().to_string()]
    );
}
