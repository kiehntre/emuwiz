//! A CHD PlayStation disc against a Redump catalogue, end to end on a
//! synthetic chdman fixture and a disposable database: scan -> audit (every
//! track hashed as Redump hashed its `.bin`) -> saved identity -> freshness.
use super::*;
use crate::dat::chd_track_audit::TRACK_SHA1;
use crate::dat::library_identity_summary::{DatProvenanceFreshness, LibraryItemHashes};
use crate::dat::limits::DatLimits;
use crate::dat::sources::DatSourceKind;
use crate::dat::sources::audit_cache::AuditCacheConfig;
use crate::dat::sources::audit_run::{DatAuditRequest, run_dat_audit_with_cache};
use crate::safe_read::TrustedRoots;
use std::sync::atomic::AtomicBool;

const SOURCE: &str = "redump-psx";

/// The two `.bin` files `redump-two-track.chd` was made from (see the
/// fixture README): name, size, CRC32, SHA-1.
const TRACKS: [(&str, u64, &str, &str); 2] = [
    (
        "Orbit (USA) (Track 1).bin",
        17 * 2352,
        "bf087800",
        "d4328d4793fcda7bec74fc60d1673c4ff690e911",
    ),
    (
        "Orbit (USA) (Track 2).bin",
        20 * 2352,
        "1f945bd7",
        "f069e31530b95e014867af48b14ad8c7f6df0c4a",
    ),
];

fn fixture() -> PathBuf {
    fixture_named("redump-two-track.chd")
}

fn fixture_named(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/chd_cdrom")
        .join(name)
}

/// A catalogue entry with a sheet and the given tracks.
fn game(name: &str, tracks: &[(&str, u64, &str, &str)]) -> String {
    let mut roms = format!(
        r#"<rom name="{name}.cue" size="200" sha1="{}"/>"#,
        "ab".repeat(20)
    );
    for (rom, size, crc, sha1) in tracks {
        roms.push_str(&format!(
            r#"<rom name="{rom}" size="{size}" crc="{crc}" sha1="{sha1}"/>"#
        ));
    }
    format!(r#"<game name="{name}">{roms}</game>"#)
}

struct Library {
    root: PathBuf,
    chd: PathBuf,
    database: Database,
}

fn library(catalogue: &str) -> Library {
    library_with(catalogue, &fixture())
}

fn library_with(catalogue: &str, chd_fixture: &Path) -> Library {
    let root = tempfile::tempdir().unwrap().keep();
    let games = root.join("games").join("psx");
    fs::create_dir_all(&games).unwrap();
    let chd = games.join("Orbit (USA).chd");
    fs::copy(chd_fixture, &chd).unwrap();
    fs::write(
        root.join("redump.dat"),
        format!(
            r#"<?xml version="1.0"?><datafile><header><name>Sony - PlayStation</name><version>2026-10-01</version><author>redump.org</author></header>{catalogue}</datafile>"#
        ),
    )
    .unwrap();
    let config = crate::Config {
        configured_source_roots: Some(vec![root.join("games")]),
        source_folders: vec![root.join("games")],
        mount_root: root.join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let mut database = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    crate::scan_and_persist(&mut database, &config, "test").unwrap();
    Library {
        root,
        chd,
        database,
    }
}

impl Library {
    /// The CHD's verdict in a fresh audit (which also saves the result).
    fn verdict(&mut self) -> crate::dat::audit::AuditVerdict {
        let chd = self.chd.clone();
        self.audit()
            .report
            .entries
            .into_iter()
            .find(|e| Path::new(&e.local_path) == chd)
            .expect("the CHD was audited")
            .verdict
    }

    fn audit(&mut self) -> crate::dat::sources::audit_run::DatAuditOutcome {
        let outcome = run_dat_audit_with_cache(
            &DatAuditRequest {
                source_id: SOURCE.into(),
                source_display_name: "Redump PSX".into(),
                dat_path: self.root.join("redump.dat"),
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
        outcome
    }

    fn summary(&self) -> Option<crate::dat::library_identity_summary::LibraryDatIdentitySummary> {
        let archive = self
            .database
            .load_archives()
            .unwrap()
            .into_iter()
            .find(|a| a.absolute_path == self.chd)
            .expect("the CHD is a library entry");
        self.database
            .library_dat_identity_summary_for_item(
                archive.id,
                SOURCE,
                Some(&LibraryItemHashes {
                    size_bytes: archive.size_bytes,
                    ..Default::default()
                }),
                None,
                true,
            )
            .unwrap()
    }
}

#[test]
fn a_chd_whose_every_track_matches_redump_is_saved_verified_and_current() {
    let mut lib = library(&game("Orbit (USA)", &TRACKS));
    let outcome = lib.audit();
    let entry = outcome
        .report
        .entries
        .iter()
        .find(|e| Path::new(&e.local_path) == lib.chd)
        .expect("the CHD was audited");
    assert_eq!(
        entry.verdict,
        crate::dat::audit::AuditVerdict::Exact {
            game_name: "Orbit (USA)".into(),
            rom_name: "Orbit (USA) (Track 1).bin".into(),
            algorithm: TRACK_SHA1,
        }
    );
    let summary = lib.summary().expect("an identity was saved for the CHD");
    assert!(summary.is_verified(), "{summary:?}");
    assert_eq!(
        summary.provenance_freshness,
        DatProvenanceFreshness::Current
    );

    // The same file, rewritten: the saved identity no longer describes it.
    let bytes = fs::read(&lib.chd).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&lib.chd, bytes).unwrap();
    let summary = lib.summary().unwrap();
    assert_ne!(
        summary.provenance_freshness,
        DatProvenanceFreshness::Current
    );
}

#[test]
fn a_chd_is_not_verified_when_one_track_differs_or_is_missing() {
    use crate::dat::audit::AuditVerdict;
    let mut wrong = TRACKS;
    wrong[1].3 = "f069e31530b95e014867af48b14ad8c7f6df0c40";
    let mut lib = library(&game("Orbit (USA)", &wrong));
    assert!(matches!(lib.verdict(), AuditVerdict::Ambiguous { .. }));
    assert!(!lib.summary().is_some_and(|s| s.is_verified()));

    // A catalogue disc with a third track the CHD does not have.
    let mut three: Vec<(&str, u64, &str, &str)> = TRACKS.to_vec();
    let sha1 = "cd".repeat(20);
    three.push(("Orbit (USA) (Track 3).bin", 2352, "0badc0de", &sha1));
    let mut lib = library(&game("Orbit (USA)", &three));
    assert!(matches!(lib.verdict(), AuditVerdict::Ambiguous { .. }));
    assert!(!lib.summary().is_some_and(|s| s.is_verified()));

    // Track 2 listed with a CRC only is not judged by SHA-1, so the disc is
    // not verified, though its first track (with a SHA-1) matches.
    let (name, size, crc, _) = TRACKS[1];
    let mut lib = library(&format!(
        r#"<game name="Orbit (USA)"><rom name="{}" size="{}" crc="{}" sha1="{}"/><rom name="{name}" size="{size}" crc="{crc}"/></game>"#,
        TRACKS[0].0, TRACKS[0].1, TRACKS[0].2, TRACKS[0].3
    ));
    assert!(matches!(lib.verdict(), AuditVerdict::Ambiguous { .. }));
}

#[test]
fn two_catalogue_discs_with_the_same_tracks_are_not_one_identity() {
    let mut lib = library(&format!(
        "{}{}",
        game("Orbit (USA)", &TRACKS),
        game("Orbit (USA) (Alt)", &TRACKS)
    ));
    assert!(matches!(
        lib.verdict(),
        crate::dat::audit::AuditVerdict::ExactMultipleCandidates { count: 2, .. }
    ));
    assert!(!lib.summary().is_some_and(|s| s.is_verified()));
}

#[test]
fn a_chd_whose_tracks_cannot_be_hashed_is_never_called_missing_from_the_catalogue() {
    // A cooked MODE1/2048 track: the CHD has no raw sectors to hash.
    let mut lib = library_with(
        &game("Orbit (USA)", &TRACKS),
        &fixture_named("cooked-mode1.chd"),
    );
    assert_eq!(
        lib.verdict(),
        crate::dat::audit::AuditVerdict::NoUsableEvidence
    );
}

#[test]
fn a_chd_with_a_repeated_track_number_is_never_verified() {
    // The fixture with its audio track declared as a second track 1: the
    // audio must not vanish and leave the data track to match a one-track
    // catalogue entry.
    let mut bytes = fs::read(fixture()).unwrap();
    let at = bytes
        .windows(7)
        .position(|window| window == b"TRACK:2")
        .unwrap();
    assert_eq!(
        bytes
            .windows(7)
            .filter(|window| *window == b"TRACK:2")
            .count(),
        1
    );
    bytes[at + 6] = b'1';
    let folder = tempfile::tempdir().unwrap();
    let repeated = folder.path().join("repeated-track.chd");
    fs::write(&repeated, &bytes).unwrap();
    for tracks in [&TRACKS[..1], &TRACKS[..]] {
        let mut lib = library_with(&game("Orbit (USA)", tracks), &repeated);
        assert_eq!(
            lib.verdict(),
            crate::dat::audit::AuditVerdict::NoUsableEvidence
        );
    }
}

#[test]
fn a_remembered_read_is_not_used_for_a_changed_file() {
    use crate::dat::chd_track_audit::audit_chd_tracks;
    let lib = library(&game("Orbit (USA)", &TRACKS));
    let parsed =
        crate::dat::parsers::parse_dat_file(&lib.root.join("redump.dat"), DatLimits::default())
            .unwrap()
            .dat;
    let index = crate::dat::index::DatIndex::build(&parsed);
    let judge = || {
        audit_chd_tracks(
            &lib.chd,
            &TrustedRoots::none(),
            &parsed.games,
            &index,
            &AtomicBool::new(false),
            true,
        )
        .unwrap()
        .verdict
    };
    assert!(matches!(
        judge(),
        crate::dat::audit::AuditVerdict::Exact { .. }
    ));
    fs::copy(fixture_named("cooked-mode1.chd"), &lib.chd).unwrap();
    assert_eq!(judge(), crate::dat::audit::AuditVerdict::NoUsableEvidence);
}

#[test]
fn a_remembered_read_is_not_used_when_this_run_may_not_read_the_file() {
    use crate::dat::audit::AuditVerdict;
    use crate::dat::chd_track_audit::audit_chd_tracks;
    let lib = library(&game("Orbit (USA)", &TRACKS));
    let parsed =
        crate::dat::parsers::parse_dat_file(&lib.root.join("redump.dat"), DatLimits::default())
            .unwrap()
            .dat;
    let index = crate::dat::index::DatIndex::build(&parsed);
    // A symlink inside the library, to the CHD beside it.
    let link = lib.chd.with_file_name("Orbit link.chd");
    std::os::unix::fs::symlink(&lib.chd, &link).unwrap();
    let judge = |trusted: &TrustedRoots| {
        audit_chd_tracks(
            &link,
            trusted,
            &parsed.games,
            &index,
            &AtomicBool::new(false),
            true,
        )
        .unwrap()
        .verdict
    };
    // A run that trusts the library follows it, and remembers the read.
    let library_root = TrustedRoots::from_paths([lib.root.join("games")]);
    assert!(matches!(judge(&library_root), AuditVerdict::Exact { .. }));
    // A run that trusts nothing may not follow it: the remembered read is not
    // an answer for it.
    assert_eq!(judge(&TrustedRoots::none()), AuditVerdict::NoUsableEvidence);
}

#[test]
fn a_chd_against_a_catalogue_that_is_not_redump_gets_no_track_identity() {
    let mut lib = library(&game("Orbit (USA)", &TRACKS));
    let dat = lib.root.join("redump.dat");
    let text = fs::read_to_string(&dat)
        .unwrap()
        .replace("redump.org", "someone");
    fs::write(&dat, text).unwrap();
    let outcome = lib.audit();
    assert!(
        !outcome
            .report
            .entries
            .iter()
            .any(|e| Path::new(&e.local_path) == lib.chd)
    );
}
