//! Loose Dreamcast GDI discs and saved DAT identity, on synthetic files and a
//! disposable database. No real disc, DAT or library is touched.
use super::*;

/// A `.gdi` descriptor is a few lines of text naming its tracks: a catalogue
/// match on it alone proves nothing about the tracks. The audit judges the
/// descriptor and every track together (`audit_loose_cue_discs`), so a
/// catalogue that knows only the descriptor never makes the disc verified.
/// (`disc_sheet_tests` covers the whole-disc match and a wrong track.)
#[test]
fn a_descriptor_only_match_never_verifies_a_loose_gdi() {
    let root = tempfile::tempdir().unwrap();
    let games = root.path().join("games").join("dreamcast").join("orbit");
    fs::create_dir_all(&games).unwrap();
    fs::write(
        games.join("orbit.gdi"),
        "3\n1 0 4 2352 track01.bin 0\n2 150 0 2352 track02.raw 0\n3 45000 4 2352 track03.bin 0\n",
    )
    .unwrap();
    for (name, sectors) in [("track01.bin", 2), ("track02.raw", 3), ("track03.bin", 4)] {
        fs::write(games.join(name), vec![1_u8; 2352 * sectors]).unwrap();
    }
    let config = crate::Config {
        configured_source_roots: None,
        source_folders: vec![root.path().join("games")],
        mount_root: root.path().join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let mut database = Database::open_or_create(root.path().join("library.sqlite3")).unwrap();
    crate::scan_and_persist(&mut database, &config, "test").unwrap();
    let rows = database.load_archives().unwrap();
    assert_eq!(rows.len(), 1, "the descriptor is the entry: {rows:?}");
    let sha1: String = {
        use sha1::{Digest, Sha1};
        Sha1::digest(fs::read(games.join("orbit.gdi")).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let dat = root.path().join("descriptors.dat");
    fs::write(
        &dat,
        format!(
            r#"<?xml version="1.0"?><datafile><header><name>D</name></header><game name="Orbit"><rom name="orbit.gdi" size="{}" sha1="{sha1}"/></game></datafile>"#,
            fs::metadata(games.join("orbit.gdi")).unwrap().len()
        ),
    )
    .unwrap();
    let outcome = crate::dat::sources::audit_run::run_dat_audit_with_cache(
        &crate::dat::sources::audit_run::DatAuditRequest {
            source_id: "descriptors".into(),
            source_display_name: "D".into(),
            dat_path: dat,
            dat_kind: crate::dat::sources::DatSourceKind::File,
            scan_root: root.path().join("games"),
            limits: crate::dat::limits::DatLimits::default(),
            policy: None,
            platform: None,
        },
        &crate::safe_read::TrustedRoots::none(),
        &std::sync::atomic::AtomicBool::new(false),
        &|_| {},
        crate::dat::sources::audit_cache::AuditCacheConfig::Disabled,
    )
    .unwrap();
    database
        .persist_library_dat_identities_from_audit(&outcome)
        .unwrap();
    assert_ne!(
        database.library_dat_states().unwrap().get(&rows[0].id),
        Some(&LibraryDatState::Verified)
    );
    assert!(database.library_dat_exact_matches().unwrap().is_empty());
}
