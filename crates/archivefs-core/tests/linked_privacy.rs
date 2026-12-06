//! Privacy boundary for linked games (owner 2026-12-05). A game reached
//! through a library link can be identified and opened locally, but the reads
//! that feed online lookups (file fingerprints) and the strict catalogued
//! identity never follow a link to a file outside the configured game
//! folders: not directly, not through a second link, not through a linked
//! folder. The boundary is decided on the real target, not the link's path.
archivefs_core::install_test_environment!();

use archivefs_core::game_identity::{
    inspect_catalogued_game_identity, inspect_library_game_identity,
};
use archivefs_core::identity_source::hashing::hash_file;
use archivefs_core::safe_read::TrustedRoots;
use archivefs_core::scan_links::{
    OnlineLinkGrants, game_file_target, library_link_roots, may_go_online, may_go_online_with,
};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

struct Library {
    _dir: tempfile::TempDir,
    source: PathBuf,
    outside: PathBuf,
}

/// `source/` is the configured game folder; `outside/` is somewhere else on
/// the machine (a downloads folder, say) that was never configured.
fn library() -> Library {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (source, outside) = (root.join("source"), root.join("outside"));
    fs::create_dir_all(source.join("sub")).unwrap();
    fs::create_dir_all(outside.join("folder")).unwrap();
    fs::write(source.join("Real.md"), b"inside the library").unwrap();
    fs::write(outside.join("Private.md"), b"outside the library").unwrap();
    fs::write(outside.join("folder/Private.md"), b"outside, in a folder").unwrap();
    // A link straight out, a link to a file inside, a link that goes out
    // through a second link that itself sits inside the library, and a
    // linked folder that leads out.
    symlink(outside.join("Private.md"), source.join("Out.md")).unwrap();
    symlink(source.join("Real.md"), source.join("In.md")).unwrap();
    symlink(outside.join("Private.md"), source.join("sub/hop.md")).unwrap();
    symlink(source.join("sub/hop.md"), source.join("Nested.md")).unwrap();
    symlink(outside.join("folder"), source.join("linked-folder")).unwrap();
    Library {
        _dir: dir,
        source,
        outside,
    }
}

#[test]
fn fingerprints_for_online_lookups_never_come_from_outside_the_game_folders() {
    let l = library();
    // The roots online lookups hash under: the configured folders, with
    // library links NOT switched on.
    let roots = TrustedRoots::from_paths([&l.source]);
    assert!(!roots.allows_library_links());
    for leaks in [
        "Out.md",
        "Nested.md",
        "sub/hop.md",
        "linked-folder/Private.md",
    ] {
        assert!(
            hash_file(&l.source.join(leaks), &roots, None).is_err(),
            "{leaks}: a file outside the game folders was fingerprinted"
        );
    }
    // A link whose real target is inside the game folders is still usable,
    // and is the same file as its target.
    let linked = hash_file(&l.source.join("In.md"), &roots, None).unwrap();
    let real = hash_file(&l.source.join("Real.md"), &roots, None).unwrap();
    assert_eq!(linked.sha1, real.sha1);
    // The files themselves were only read.
    assert_eq!(
        fs::read(l.outside.join("Private.md")).unwrap(),
        b"outside the library"
    );
}

#[test]
fn strict_identity_refuses_links_and_the_local_reading_works_and_says_where_the_file_is() {
    let l = library();
    let private =
        inspect_catalogued_game_identity(&l.outside.join("Private.md"), Some("MegaDrive"));
    let fingerprint = private
        .verified_loose_rom_sha256()
        .expect("the fixture is a readable game file")
        .to_string();
    for row in ["Out.md", "Nested.md", "linked-folder/Private.md"] {
        let path = l.source.join(row);
        // The reading every other feature uses: no link is followed.
        assert_eq!(
            inspect_catalogued_game_identity(&path, Some("MegaDrive")).verified_loose_rom_sha256(),
            None,
            "{row}: the strict reading followed a link"
        );
        // Local use (Play, Game Details): the game is opened through the link.
        let local = inspect_library_game_identity(&path, Some("MegaDrive"));
        assert!(
            local.verified_loose_rom_sha256().is_some(),
            "{row}: the linked game cannot be identified locally"
        );
        // And whoever opens it is told its real place is outside the game
        // folders, decided on the resolved target, not on the link's path.
        let opened = game_file_target(&path, &TrustedRoots::from_paths([&l.source])).unwrap();
        assert!(opened.via_link, "{row}");
        assert!(
            opened.outside_sources,
            "{row}: reported as inside the game folders"
        );
        assert!(opened.binding.target.starts_with(&l.outside), "{row}");
    }
    assert_eq!(
        inspect_library_game_identity(&l.source.join("Out.md"), Some("MegaDrive"))
            .verified_loose_rom_sha256(),
        Some(fingerprint.as_str())
    );
    // A link that stays inside the game folders is not flagged.
    let inside = game_file_target(
        &l.source.join("In.md"),
        &TrustedRoots::from_paths([&l.source]),
    )
    .unwrap();
    assert!(inside.via_link && !inside.outside_sources);
    // The link-aware roots are an explicit opt-in, never the default.
    assert!(library_link_roots(&l.source.join("Out.md")).allows_library_links());
    assert!(!TrustedRoots::none().allows_library_links());
}

#[test]
fn the_one_online_check_decides_on_where_the_game_really_is() {
    let l = library();
    let sources = [l.source.clone()];
    for (row, allowed) in [
        ("Real.md", true),
        ("In.md", true),
        ("Out.md", false),
        ("Nested.md", false),
        ("sub/hop.md", false),
        ("linked-folder/Private.md", false),
        ("linked-folder", false),
        ("Missing.md", false),
    ] {
        // A row that is simply absent is not a link and stays a row of its
        // source; only the linked ones are decided by their target.
        let expected = allowed || row == "Missing.md";
        assert_eq!(
            may_go_online(&l.source.join(row), &sources),
            expected,
            "{row}"
        );
    }
    // A broken link and a loop are never allowed.
    symlink(l.outside.join("gone.md"), l.source.join("Broken.md")).unwrap();
    symlink(l.source.join("Loop.md"), l.source.join("Loop.md")).unwrap();
    assert!(!may_go_online(&l.source.join("Broken.md"), &sources));
    assert!(!may_go_online(&l.source.join("Loop.md"), &sources));
    // A row of no configured folder is never allowed.
    assert!(!may_go_online(&l.outside.join("Private.md"), &sources));
    assert!(!may_go_online(&l.source.join("Real.md"), &[]));
}

/// The person can authorise a linked game for online lookups without making
/// the folder it really sits in a game folder. One mechanism for file links
/// and folder links; nothing else in that folder is authorised; a link that
/// later leads somewhere else must be authorised again.
#[test]
fn an_authorised_link_may_go_online_and_nothing_else_does() {
    let l = library();
    let sources = [l.source.clone()];
    fs::write(l.outside.join("Unrelated.md"), b"never authorised").unwrap();
    symlink(l.outside.join("Unrelated.md"), l.source.join("Other.md")).unwrap();
    let mut grants = OnlineLinkGrants::default();
    let online = |row: &str, grants: &OnlineLinkGrants| {
        may_go_online_with(&l.source.join(row), &sources, grants)
    };

    // Default: nothing outside the game folders.
    assert!(!online("Out.md", &grants));

    // A file link: exactly that game, not its neighbour in the same folder.
    assert_eq!(
        grants.authorise(&l.source.join("Out.md")).unwrap(),
        l.outside.join("Private.md")
    );
    assert!(online("Out.md", &grants));
    assert!(!online("Other.md", &grants));
    assert!(!online("linked-folder/Private.md", &grants));
    // The same file reached by a different, unauthorised link is not covered.
    assert!(!online("Nested.md", &grants));

    // A folder link: the games below it, by the same mechanism.
    grants.authorise(&l.source.join("linked-folder")).unwrap();
    assert!(online("linked-folder/Private.md", &grants));
    assert!(online("linked-folder", &grants));
    // A link inside the authorised folder that leads out of it is not covered.
    symlink(
        l.outside.join("Unrelated.md"),
        l.outside.join("folder/Escape.md"),
    )
    .unwrap();
    assert!(!online("linked-folder/Escape.md", &grants));

    // Only links can be authorised: not a plain file, not a broken link.
    assert!(grants.authorise(&l.outside.join("Unrelated.md")).is_err());
    symlink(l.outside.join("gone.md"), l.source.join("Broken.md")).unwrap();
    assert!(grants.authorise(&l.source.join("Broken.md")).is_err());

    // The link is pointed somewhere else: the authorisation no longer
    // applies and has to be given again.
    fs::remove_file(l.source.join("Out.md")).unwrap();
    symlink(l.outside.join("Unrelated.md"), l.source.join("Out.md")).unwrap();
    assert!(!online("Out.md", &grants));
    assert!(grants.needs_renewal(&l.source.join("Out.md")));
    grants.authorise(&l.source.join("Out.md")).unwrap();
    assert!(online("Out.md", &grants));
    assert!(!grants.needs_renewal(&l.source.join("Out.md")));

    // Saved and read back, the same answers; withdrawn, protected again.
    grants.save().unwrap();
    let mut saved = OnlineLinkGrants::load();
    assert_eq!(saved, grants);
    assert!(may_go_online(&l.source.join("Out.md"), &sources));
    assert!(saved.withdraw(&l.source.join("Out.md")));
    saved.save().unwrap();
    assert!(!may_go_online(&l.source.join("Out.md"), &sources));
    // The files were only ever read.
    assert_eq!(
        fs::read(l.outside.join("Unrelated.md")).unwrap(),
        b"never authorised"
    );
}
