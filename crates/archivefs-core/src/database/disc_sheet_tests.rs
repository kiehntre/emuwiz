//! Loose CUE and GDI discs of the systems whose sheets a normal scan lists,
//! on synthetic files and a disposable database: scan -> whole-disc identity
//! -> freshness -> launch content. No real disc, DAT or library is touched.
use super::*;
use crate::dat::limits::DatLimits;
use crate::dat::sources::DatSourceKind;
use crate::dat::sources::audit_cache::AuditCacheConfig;
use crate::dat::sources::audit_run::{DatAuditRequest, run_dat_audit_with_cache};
use crate::ingestion::disc_sheet::inspect_listed_sheet;
use crate::launch::evidence_bridge::launch_content_ref_for_unmounted;
use crate::launch::planning::LaunchContainerKind;
use crate::safe_read::TrustedRoots;
use sha1::{Digest, Sha1};
use std::sync::atomic::AtomicBool;

const SOURCE: &str = "disc-sheets";

pub(crate) struct Disc {
    pub platform: &'static str,
    pub sheet: &'static str,
    /// Every file, the sheet first.
    pub files: Vec<(String, Vec<u8>)>,
}

fn cue(platform: &'static str, name: &'static str, tracks: &[(&str, usize)]) -> Disc {
    let mut text = String::new();
    let mut files = Vec::new();
    for (i, (mode, sector)) in tracks.iter().enumerate() {
        let n = i + 1;
        let file = format!("{} (Track {n}).bin", name.trim_end_matches(".cue"));
        text.push_str(&format!(
            "FILE \"{file}\" BINARY\n  TRACK {n:02} {mode}\n    INDEX 01 00:00:00\n"
        ));
        files.push((file, vec![n as u8; sector * (10 + n)]));
    }
    files.insert(0, (name.into(), text.into_bytes()));
    Disc {
        platform,
        sheet: name,
        files,
    }
}

/// A Redump-style Dreamcast disc: one file per track, areas in comments.
pub(crate) fn gd_rom_cue() -> Disc {
    let mut disc = cue(
        "Dreamcast",
        "Tide (USA).cue",
        &[("MODE1/2352", 2352), ("AUDIO", 2352), ("MODE1/2352", 2352)],
    );
    let text = String::from_utf8(disc.files[0].1.clone()).unwrap();
    let third = text.find("FILE \"Tide (USA) (Track 3)").unwrap();
    disc.files[0].1 = format!(
        "REM SINGLE-DENSITY AREA\n{}REM HIGH-DENSITY AREA\n{}",
        &text[..third],
        &text[third..]
    )
    .into_bytes();
    disc
}

/// (folder a person would use, one representative disc)
pub(crate) fn discs() -> Vec<(&'static str, Disc)> {
    let gdi =
        "3\n1 0 4 2352 track01.bin 0\n2 600 0 2352 track02.raw 0\n3 45000 4 2048 track03.iso 0\n";
    vec![
        (
            "saturn",
            cue(
                "Saturn",
                "Ring (USA).cue",
                &[("MODE1/2352", 2352), ("AUDIO", 2352)],
            ),
        ),
        (
            "segacd",
            cue(
                "Sega CD",
                "Moon (USA).cue",
                &[("MODE1/2352", 2352), ("AUDIO", 2352), ("AUDIO", 2352)],
            ),
        ),
        (
            "pcenginecd",
            cue(
                "PC Engine CD",
                "Star (Japan).cue",
                &[
                    ("AUDIO", 2352),
                    ("MODE1/2352", 2352),
                    ("AUDIO", 2352),
                    ("MODE1/2352", 2352),
                ],
            ),
        ),
        ("dreamcast", gd_rom_cue()),
        (
            "dreamcast",
            Disc {
                platform: "Dreamcast",
                sheet: "Wave (USA).gdi",
                files: vec![
                    ("Wave (USA).gdi".into(), gdi.as_bytes().to_vec()),
                    ("track01.bin".into(), vec![1; 2352 * 10]),
                    ("track02.raw".into(), vec![2; 2352 * 10]),
                    ("track03.iso".into(), vec![3; 2048 * 40]),
                ],
            },
        ),
    ]
}

pub(crate) fn write(folder: &Path, disc: &Disc) {
    fs::create_dir_all(folder).unwrap();
    for (name, bytes) in &disc.files {
        fs::write(folder.join(name), bytes).unwrap();
    }
}

fn config(root: &Path) -> crate::Config {
    crate::Config {
        configured_source_roots: Some(vec![root.join("games")]),
        source_folders: vec![root.join("games")],
        mount_root: root.join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    }
}

struct Library {
    root: PathBuf,
    folder: PathBuf,
    database: Database,
}

fn library(folder: &str, disc: &Disc) -> Library {
    let root = tempfile::tempdir().unwrap().keep();
    let games = root.join("games").join(folder);
    write(&games, disc);
    let mut database = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    crate::scan_and_persist(&mut database, &config(&root), "test").unwrap();
    Library {
        root,
        folder: games,
        database,
    }
}

impl Library {
    fn rows(&self) -> Vec<PersistedArchive> {
        self.database.load_archives().unwrap()
    }

    fn rescan(&mut self) -> ScanPersistSummary {
        crate::scan_and_persist(&mut self.database, &config(&self.root), "again").unwrap()
    }

    fn audit(&mut self, disc: &Disc) {
        let roms: String = disc
            .files
            .iter()
            .map(|(name, bytes)| {
                let sha1: String = Sha1::digest(bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                format!(
                    r#"<rom name="{name}" size="{}" sha1="{sha1}"/>"#,
                    bytes.len()
                )
            })
            .collect();
        let dat = self.root.join("discs.dat");
        fs::write(
            &dat,
            format!(
                r#"<?xml version="1.0"?><datafile><header><name>{}</name><version>1</version><author>redump.org</author></header><game name="Right Disc">{roms}</game></datafile>"#,
                match disc.platform {
                    "Saturn" => "Sega - Saturn",
                    "Sega CD" => "Sega - Mega CD &amp; Sega CD",
                    "PC Engine CD" => "NEC - PC Engine CD &amp; TurboGrafx CD",
                    _ => "Sega - Dreamcast",
                }
            ),
        )
        .unwrap();
        let outcome = run_dat_audit_with_cache(
            &DatAuditRequest {
                source_id: SOURCE.into(),
                source_display_name: "Discs".into(),
                dat_path: dat,
                dat_kind: DatSourceKind::File,
                scan_root: self.root.join("games"),
                limits: DatLimits::default(),
                policy: None,
                platform: None,
            },
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
            AuditCacheConfig::Disabled,
        )
        .unwrap();
        self.database
            .persist_library_dat_identities_from_audit(&outcome)
            .unwrap();
    }

    fn verified(&self) -> bool {
        let id = self.rows()[0].id;
        self.database.library_dat_states().unwrap().get(&id) == Some(&LibraryDatState::Verified)
    }
}

#[test]
fn a_whole_disc_is_one_entry_and_no_track_is_a_game() {
    for (folder, disc) in discs() {
        let mut lib = library(folder, &disc);
        let rows = lib.rows();
        assert_eq!(rows.len(), 1, "{folder}: {rows:?}");
        assert_eq!(rows[0].absolute_path, lib.folder.join(disc.sheet));
        assert_eq!(rows[0].platform.as_deref(), Some(disc.platform));
        let named = inspect_listed_sheet(&rows[0].absolute_path).unwrap();
        let expected: Vec<PathBuf> = disc.files[1..]
            .iter()
            .map(|(name, _)| lib.folder.join(name))
            .collect();
        assert_eq!(named, expected, "{folder}");
        // A second scan changes nothing: the same one entry.
        let id = rows[0].id;
        lib.rescan();
        assert_eq!(
            lib.rows().iter().map(|r| r.id).collect::<Vec<_>>(),
            [id],
            "{folder}"
        );
    }
}

#[test]
fn a_discs_identity_needs_every_file_and_follows_every_file() {
    for (folder, disc) in discs() {
        let mut lib = library(folder, &disc);
        lib.audit(&disc);
        let id = lib.rows()[0].id;
        assert!(
            lib.verified(),
            "{folder}: {:?}",
            lib.database
                .library_dat_identity_for_item(id, SOURCE)
                .unwrap()
                .map(|saved| saved.verification_state)
        );
        let saved = lib
            .database
            .library_dat_identity_for_item(id, SOURCE)
            .unwrap()
            .unwrap();
        assert_eq!(saved.disc_members.len(), disc.files.len(), "{folder}");
        // One track replaced by other bytes of the same size.
        let (name, bytes) = disc.files.last().unwrap();
        fs::write(lib.folder.join(name), vec![0xEE; bytes.len()]).unwrap();
        assert!(!lib.verified(), "{folder}: a changed track");
        // A right sheet with a wrong track is not the disc.
        lib.audit(&disc);
        assert!(!lib.verified(), "{folder}: a wrong track");
    }
}

#[test]
fn launch_content_is_the_sheet_only_while_the_disc_is_whole() {
    for (folder, disc) in discs() {
        let lib = library(folder, &disc);
        let sheet = lib.folder.join(disc.sheet);
        let of = || launch_content_ref_for_unmounted(ArchiveKind::DirectGameImage, &sheet).unwrap();
        let content = of();
        if disc.platform == "Dreamcast" && disc.sheet.ends_with(".cue") {
            assert_eq!(content.resolved_path, None);
            assert!(content.provenance.contains("not played yet"));
            continue;
        }
        assert_eq!(content.resolved_path.as_ref(), Some(&sheet), "{folder}");
        assert_eq!(content.container, Some(LaunchContainerKind::PlainFile));
        fs::remove_file(lib.folder.join(&disc.files.last().unwrap().0)).unwrap();
        let broken = of();
        assert_eq!(broken.resolved_path, None, "{folder}");
        assert!(
            broken.provenance.contains("cannot be launched"),
            "{}",
            broken.provenance
        );
    }
}

#[test]
fn an_incomplete_ambiguous_or_foreign_sheet_is_reported_and_not_listed() {
    for (folder, disc) in discs() {
        // Incomplete: reported as invalid, and nothing becomes a game.
        let mut partial = Disc {
            files: disc.files.clone(),
            ..discs().into_iter().find(|(f, _)| *f == folder).unwrap().1
        };
        partial.files.remove(1);
        let mut lib = library(folder, &partial);
        assert!(
            lib.rows()
                .iter()
                .all(|r| r.absolute_path != lib.folder.join(disc.sheet)),
            "{folder}"
        );
        let summary = lib.rescan();
        assert!(
            summary
                .skipped_files
                .iter()
                .any(|s| s.path == lib.folder.join(disc.sheet)
                    && s.reason == crate::SkipReason::InvalidContent),
            "{folder}: {:?}",
            summary.skipped_files
        );
        // Two sheets that claim the same tracks: neither is listed.
        let mut lib = library(folder, &disc);
        let copy = lib.folder.join(format!("Copy of {}", disc.sheet));
        fs::copy(lib.folder.join(disc.sheet), &copy).unwrap();
        lib.rescan();
        assert!(
            lib.rows().iter().all(|r| r.absolute_path != copy),
            "{folder}"
        );
        // Neither is listed when both are there from the start.
        let mut two = Disc {
            files: disc.files.clone(),
            ..discs().into_iter().find(|(f, _)| *f == folder).unwrap().1
        };
        two.files
            .push((format!("Copy of {}", disc.sheet), disc.files[0].1.clone()));
        assert!(
            library(folder, &two).rows().iter().all(|r| {
                let e = r.absolute_path.extension().unwrap();
                e != "cue" && e != "gdi"
            }),
            "{folder}"
        );
    }
    // The same sheet where no folder names a listed system.
    let (_, saturn) = discs().remove(0);
    assert!(library("3do", &saturn).rows().is_empty());
}

/// A Dreamcast CUE needs the area markers and the GD-ROM order, a copy kept as
/// GDI too is one game, and the same sheet elsewhere is not a Dreamcast disc.
#[test]
fn a_dreamcast_cue_is_listed_only_as_a_whole_gd_rom() {
    let listed = |change: &dyn Fn(&mut Disc), folder: &str| {
        let mut disc = gd_rom_cue();
        change(&mut disc);
        let lib = library(folder, &disc);
        let sheet = lib.folder.join(disc.sheet);
        lib.rows().iter().any(|r| r.absolute_path == sheet)
    };
    let edit = |from: &'static str, to: &'static str| {
        move |disc: &mut Disc| {
            let text = String::from_utf8(disc.files[0].1.clone()).unwrap();
            assert!(text.contains(from));
            disc.files[0].1 = text.replacen(from, to, 1).into_bytes();
        }
    };
    assert!(listed(&|_| {}, "dreamcast"));
    assert!(!listed(&edit("REM SINGLE-DENSITY AREA\n", ""), "dreamcast"));
    assert!(!listed(&edit("REM HIGH-DENSITY AREA\n", ""), "dreamcast"));
    assert!(!listed(
        &edit("REM HIGH-DENSITY AREA", "REM SINGLE-DENSITY AREA"),
        "dreamcast"
    ));
    assert!(!listed(
        &edit("TRACK 02 AUDIO", "TRACK 02 MODE1/2352"),
        "dreamcast"
    ));
    assert!(!listed(
        &edit("TRACK 03 MODE1/2352", "TRACK 03 AUDIO"),
        "dreamcast"
    ));
    assert!(!listed(
        &edit(
            "TRACK 03 MODE1/2352\n    INDEX 01 00:00:00",
            "TRACK 03 MODE1/2352\n    INDEX 01 00:00:02"
        ),
        "dreamcast"
    ));
    assert!(!listed(
        &edit(
            "REM HIGH-DENSITY AREA",
            "REM SESSION 02\nREM HIGH-DENSITY AREA"
        ),
        "dreamcast"
    ));
    assert!(!listed(&|d| d.files[3].1.clear(), "dreamcast"));
    // Another system's folder decides by its own rules (a Saturn disc may
    // hold data then audio then data), and none calls it a Dreamcast game.
    let saturn = library("saturn", &gd_rom_cue());
    assert!(
        saturn
            .rows()
            .iter()
            .all(|r| r.platform.as_deref() == Some("Saturn"))
    );
}

/// The same tracks kept as GDI and CUE are one game, and which of them is the
/// entry never changes under a library that already has one.
#[test]
fn a_gd_rom_kept_as_gdi_and_cue_is_one_entry() {
    let gdi = "Tide (USA).gdi";
    let mut text = String::from("3\n");
    for (n, (lba, kind)) in [(0, 4), (600, 0), (45000, 4)].iter().enumerate() {
        text.push_str(&format!(
            "{} {lba} {kind} 2352 \"Tide (USA) (Track {}).bin\" 0\n",
            n + 1,
            n + 1
        ));
    }
    let sheets = |lib: &Library| {
        lib.rows()
            .iter()
            .map(|r| r.absolute_path.file_name().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    // Both new: the GDI, and only it, scan after scan.
    let mut both = gd_rom_cue();
    both.files.push((gdi.into(), text.clone().into_bytes()));
    let mut lib = library("dreamcast", &both);
    assert_eq!(sheets(&lib), [gdi]);
    lib.rescan();
    assert_eq!(sheets(&lib), [gdi]);
    // The CUE was the entry first: it stays, with its id, and is the only one.
    let disc = gd_rom_cue();
    let mut lib = library("dreamcast", &disc);
    let id = lib.rows()[0].id;
    fs::write(lib.folder.join(gdi), &text).unwrap();
    for _ in 0..2 {
        lib.rescan();
        let rows = lib.rows();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].last_verified_missing_at, None);
        assert_eq!(sheets(&lib), [disc.sheet]);
    }
    // A GDI that names fewer tracks than the CUE is another disc's: both stay.
    let mut longer = cue(
        "Dreamcast",
        "Tide (USA).cue",
        &[
            ("MODE1/2352", 2352),
            ("AUDIO", 2352),
            ("MODE1/2352", 2352),
            ("AUDIO", 2352),
        ],
    );
    let all = String::from_utf8(longer.files[0].1.clone()).unwrap();
    let third = all.find("FILE \"Tide (USA) (Track 3)").unwrap();
    longer.files[0].1 = format!(
        "REM SINGLE-DENSITY AREA\n{}REM HIGH-DENSITY AREA\n{}",
        &all[..third],
        &all[third..]
    )
    .into_bytes();
    longer.files.push((gdi.into(), text.into_bytes()));
    assert_eq!(library("dreamcast", &longer).rows().len(), 2);
}

/// A GDI is listed for what it states, with one or more data tracks in the
/// high-density area, and never with tracks out of place.
#[test]
fn a_gdi_is_listed_by_its_stated_layout() {
    let listed = |text: &str| {
        let mut disc = discs().pop().unwrap().1;
        disc.files[0].1 = text.as_bytes().to_vec();
        disc.files.push(("track04.raw".into(), vec![4; 2352 * 10]));
        disc.files.push(("track05.bin".into(), vec![5; 2352 * 10]));
        let lib = library("dreamcast", &disc);
        let sheet = lib.folder.join(disc.sheet);
        lib.rows().iter().any(|r| r.absolute_path == sheet)
    };
    let head = "1 0 4 2352 track01.bin 0\n2 600 0 2352 track02.raw 0\n";
    let three = "3 45000 4 2048 track03.iso 0\n";
    let four = "4 46000 0 2352 track04.raw 0\n";
    let five = "5 47000 4 2352 track05.bin 0\n";
    assert!(listed(&format!("3\n{head}{three}")));
    assert!(listed(&format!("5\n{head}{three}{four}{five}")));
    for refused in [
        "1\n1 45000 4 2048 track03.iso 0\n".to_string(),
        format!("3\n{head}3 45001 4 2048 track03.iso 0\n"),
        format!("3\n{head}3 45000 0 2352 track04.raw 0\n"),
        format!("3\n{head}3 45000 4 2048 track03.iso 2048\n"),
        format!("3\n{head}4 45000 4 2048 track03.iso 0\n"),
        format!("4\n{head}{three}4 45039 0 2352 track04.raw 0\n"),
        format!("3\n1 0 4 2352 track01.bin 0\n2 9 0 2352 track02.raw 0\n{three}"),
    ] {
        assert!(!listed(&refused), "{refused}");
    }
}

/// Play refuses a Dreamcast CUE by what it is, not where it is kept, and a
/// listed disc that is no longer whole.
#[test]
fn play_is_withheld_whatever_folder_a_sheet_is_in() {
    use crate::ingestion::disc_sheet::{launch_refusal, launch_withheld};
    let root = tempfile::tempdir().unwrap();
    for folder in ["dreamcast", "new", "saturn"] {
        let games = root.path().join(folder);
        write(&games, &gd_rom_cue());
        let sheet = games.join("Tide (USA).cue");
        assert!(launch_withheld(&sheet).is_some(), "{folder}");
        assert!(launch_refusal(&sheet, "Dreamcast").is_some(), "{folder}");
        let content = launch_content_ref_for_unmounted(ArchiveKind::DirectGameImage, &sheet);
        assert_eq!(content.unwrap().resolved_path, None, "{folder}");
        let playlist = crate::launch::multidisc_launch::cue_companions_ok(&[sheet]);
        assert!(playlist.unwrap_err().contains("not played yet"));
    }
    for (folder, disc) in discs() {
        let games = root.path().join("whole").join(folder);
        write(&games, &disc);
        let sheet = games.join(disc.sheet);
        let withheld = disc.platform == "Dreamcast" && disc.sheet.ends_with(".cue");
        assert_eq!(launch_refusal(&sheet, disc.platform).is_some(), withheld);
        fs::remove_file(games.join(&disc.files.last().unwrap().0)).unwrap();
        assert!(launch_refusal(&sheet, disc.platform).is_some(), "{folder}");
        assert_eq!(launch_refusal(&sheet, "PSX"), None);
    }
}

/// An ISO already in the library keeps its entry (and everything recorded on
/// it) when a sheet that names it turns up; an ISO whose only sheet is broken
/// stays a game.
#[test]
fn an_iso_is_hidden_only_for_a_whole_listed_disc() {
    let (_, disc) = discs().pop().unwrap();
    let mut broken = disc;
    broken.files.remove(1);
    let lib = library("dreamcast", &broken);
    let rows = lib.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].absolute_path, lib.folder.join("track03.iso"));
    let id = rows[0].id;
    // The missing track arrives; the known ISO is not lost.
    let mut lib = lib;
    fs::write(lib.folder.join("track01.bin"), vec![1; 2352 * 10]).unwrap();
    lib.rescan();
    let rows = lib.rows();
    assert!(
        rows.iter()
            .any(|r| r.id == id && r.last_verified_missing_at.is_none()),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.absolute_path == lib.folder.join("Wave (USA).gdi"))
    );
    // Nor when its own facts change, so nothing cached can answer for it.
    fs::write(lib.folder.join("track03.iso"), vec![9; 2048 * 41]).unwrap();
    lib.rescan();
    assert!(
        lib.rows()
            .iter()
            .any(|r| r.id == id && r.last_verified_missing_at.is_none())
    );
}

/// A legacy sheet row of a system whose sheets are not listed, or a Missing
/// sheet that came back broken, hides no ISO.
#[test]
fn an_iso_is_hidden_only_by_a_present_listed_sheet() {
    use crate::ingestion::disc_sheet::twin_of_listed;
    let root = tempfile::tempdir().unwrap();
    let (_, disc) = discs().pop().unwrap();
    write(root.path(), &disc);
    let iso = root.path().join("track03.iso");
    let sheet = root.path().join(disc.sheet);
    let hidden = |platform: &str, row: Option<bool>| {
        twin_of_listed(&iso, platform, &|path| {
            (path == sheet).then_some(row).flatten()
        })
    };
    assert!(hidden("Dreamcast", Some(true)));
    assert!(!hidden("Dreamcast", Some(false)));
    assert!(!hidden("Dreamcast", None));
    assert!(!hidden("PS2", Some(true)));
    assert!(!hidden("", Some(true)));
}

/// A library on FUSE (mergerfs, say) is checked like any other; only the
/// mounts Play makes for itself are exempt.
#[test]
fn a_fuse_library_is_not_exempt_from_the_play_gate() {
    use crate::ingestion::disc_sheet::launch_refusal;
    use crate::transform::fscompat::test_override;
    let root = tempfile::tempdir().unwrap();
    let (_, saturn) = discs().remove(0);
    write(root.path(), &saturn);
    // No area markers, so only the row's system says what it is.
    let sheet = root.path().join(saturn.sheet);
    let private = tempfile::tempdir_in(crate::archive_mount_stage::mount_base()).unwrap();
    write(private.path(), &saturn);
    let staged = private.path().join(saturn.sheet);
    assert!(launch_refusal(&staged, "Dreamcast").is_some());
    test_override::set(|_, facts| {
        let mut facts = facts.clone();
        facts.fstype = "fuse.mergerfs".into();
        Some(Ok(facts))
    });
    let (library, mounted) = (
        launch_refusal(&sheet, "Dreamcast"),
        launch_refusal(&staged, "Dreamcast"),
    );
    test_override::clear();
    assert!(library.is_some());
    assert_eq!(mounted, None);
}

/// A disc in the library that loses a track does not turn another of its
/// tracks into a game, in that scan or a later one.
#[test]
fn a_broken_listed_disc_never_turns_a_track_into_a_game() {
    let (_, disc) = discs().pop().unwrap();
    let mut lib = library("dreamcast", &disc);
    assert_eq!(lib.rows().len(), 1);
    fs::remove_file(lib.folder.join("track01.bin")).unwrap();
    for _ in 0..3 {
        lib.rescan();
        let rows = lib.rows();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].absolute_path, lib.folder.join(disc.sheet));
    }
}

/// What a scan by this build would list or change for disc sheets, against a
/// copy of a library database. Read-only: it opens the copy read-only, walks
/// local library folders without following links or entering other mounts,
/// and reads sheets only. `EMUWIZ_DISC_REPORT_DB=<copy>`
/// `EMUWIZ_DISC_REPORT_OUT=<json>`, run with `--ignored`.
#[test]
#[ignore = "needs a copy of a library database"]
fn disc_discovery_report() {
    use crate::ingestion::disc_sheet::{inspect_disc_sheet, is_listed_discs_track};
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::os::unix::fs::MetadataExt;
    let copy = PathBuf::from(std::env::var_os("EMUWIZ_DISC_REPORT_DB").unwrap());
    let out = PathBuf::from(std::env::var_os("EMUWIZ_DISC_REPORT_OUT").unwrap());
    for path in [&copy, out.parent().unwrap()] {
        let real = fs::canonicalize(path).unwrap();
        for live in ["emuwiz", "archivefs"] {
            assert!(
                !real.ends_with(live) && !real.parent().unwrap().ends_with(live),
                "{} is an application folder, not a scratch copy",
                real.display()
            );
        }
    }
    let db = Database::open_read_only(&copy).unwrap();
    let rows = db.load_archives().unwrap();
    let by_path: HashMap<&Path, &PersistedArchive> = rows
        .iter()
        .map(|r| (r.absolute_path.as_path(), r))
        .collect();
    // A title without its region and disc tags, for "may be the same game".
    let title = |p: &Path| {
        let stem = p.file_stem().unwrap_or_default().to_string_lossy();
        let end = stem.find(['(', '[']).unwrap_or(stem.len());
        stem[..end]
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    };
    let mut titles: HashMap<(String, String), Vec<&Path>> = HashMap::new();
    for r in &rows {
        if let Some(platform) = &r.platform {
            titles
                .entry((platform.clone(), title(&r.absolute_path)))
                .or_default()
                .push(&r.absolute_path);
        }
    }
    type Lists = BTreeMap<String, Vec<String>>;
    let (mut added, mut already, mut refused, mut twins, mut tracks) = (
        Lists::new(),
        Lists::new(),
        Lists::new(),
        Lists::new(),
        Lists::new(),
    );
    let mut other = Lists::new();
    let (mut skipped, mut covered) = (Vec::new(), Vec::new());
    let mut seen = HashSet::new();
    for source in db.list_source_folders().unwrap() {
        let root = source.path.clone();
        let local = crate::transform::fscompat::inspect(&root)
            .is_ok_and(|facts| ["ext4", "xfs", "btrfs"].contains(&facts.fstype.as_str()));
        if !local {
            skipped.push(format!("{}: not on a local drive", root.display()));
            continue;
        }
        let device = fs::metadata(&root).unwrap().dev();
        covered.push(root.display().to_string());
        let mut folders = vec![root.clone()];
        while let Some(folder) = folders.pop() {
            let Ok(entries) = fs::read_dir(&folder) else {
                skipped.push(format!("{}: unreadable", folder.display()));
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.is_dir() {
                    if meta.dev() == device {
                        folders.push(path);
                    } else {
                        skipped.push(format!("{}: another mount", path.display()));
                    }
                    continue;
                }
                let Some(extension) = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                else {
                    continue;
                };
                if !meta.is_file() || !seen.insert(path.clone()) {
                    continue;
                }
                let text = path.display().to_string();
                if extension == "iso" {
                    for sheet in ["cue", "gdi"] {
                        if let Some(platform) = crate::disc_sheet_platform(&path, &root, sheet)
                            && is_listed_discs_track(&path, platform)
                        {
                            let known = if by_path.contains_key(path.as_path()) {
                                "in the library, kept"
                            } else {
                                "not listed"
                            };
                            tracks
                                .entry(platform.into())
                                .or_default()
                                .push(format!("{text} ({known})"));
                        }
                    }
                    continue;
                }
                let Some(platform) = crate::disc_sheet_platform(&path, &root, &extension) else {
                    if ["cue", "gdi"].contains(&extension.as_str()) {
                        let system =
                            crate::detect_platform_from_folder_alias_with_match(&path, &root)
                                .map_or("(no system folder)", |(platform, _)| platform);
                        other
                            .entry(format!("{system} .{extension}"))
                            .or_default()
                            .push(text);
                    }
                    continue;
                };
                let kind = format!("{platform} .{extension}");
                match inspect_disc_sheet(&path, platform) {
                    Err(why) => refused
                        .entry(kind.clone())
                        .or_default()
                        .push(format!("{text}: {why}")),
                    Ok(files) => {
                        if by_path.contains_key(path.as_path()) {
                            already.entry(kind.clone()).or_default().push(text);
                            continue;
                        }
                        let mut same: Vec<String> = files
                            .iter()
                            .filter(|f| by_path.contains_key(f.as_path()))
                            .map(|f| format!("its track {} is an entry", f.display()))
                            .collect();
                        if let Some(others) = titles.get(&(platform.to_string(), title(&path))) {
                            same.extend(others.iter().map(|p| p.display().to_string()));
                        }
                        if !same.is_empty() {
                            twins
                                .entry(kind.clone())
                                .or_default()
                                .push(format!("{text} ~ {}", same.join(" | ")));
                        }
                        added.entry(kind.clone()).or_default().push(text);
                    }
                }
            }
        }
    }
    let report = serde_json::json!({
        "covered": covered, "not_covered": skipped, "added": added, "already_listed": already,
        "incomplete_or_ambiguous": refused, "possible_duplicates": twins, "track_isos": tracks,
        "sheets_of_systems_not_listed": other,
    });
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&out)
        .unwrap();
    serde_json::to_writer_pretty(file, &report).unwrap();
}
