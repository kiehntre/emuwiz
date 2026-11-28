use super::*;
use crate::cheat_finder::cheat_store::KIND_FREEZE;
use crate::patch_manager::CheatInstallOutcome;

fn gb(name: &str, kind: &str, address: u32, value: u32) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        stage: Stage::BehaviourVerified,
        evidence: "seen here".into(),
        profile: GAME_BOY_PROFILE.into(),
        region: "RAM 0xc000-0xcfff".into(),
        address,
        ty: "u8".into(),
        value,
        kind: kind.into(),
        enabled: false,
        core_sha256: "ab".repeat(32),
        saved_at: 1,
        carried: None,
        also_verified: Vec::new(),
    }
}

fn core() -> Option<&'static str> {
    Some("abababababababababababababababababababababababababababababababab")
}

/// Owner 2026-11-28: only verified Game Boy freeze cheats, one byte in fixed
/// work RAM, verified for RetroArch's own core; a set-once cheat is never
/// turned into a freeze, and says why.
#[test]
fn only_verified_game_boy_freezes_for_this_core_are_exported_and_set_once_says_why() {
    let held = gb("Level time held", KIND_FREEZE, 0xcfe1, 2);
    let once = gb("More level time", KIND_SET_ONCE, 0xcfe1, 2);
    let mut tested = gb("Only tested", KIND_FREEZE, 0xc010, 1);
    tested.stage = Stage::WriteTested;
    let mut wide = gb("Wide", KIND_FREEZE, 0xc020, 300);
    wide.ty = "u16le".into();
    let banked = gb("Banked", KIND_FREEZE, 0xd854, 3);
    let mut spectrum = gb("Lives", KIND_FREEZE, 0x85cc, 6);
    spectrum.profile = "spectrum-48k-fuse".into();
    let mut other_core = gb("Other build", KIND_FREEZE, 0xc030, 4);
    other_core.core_sha256 = "cd".repeat(32);
    let all = [
        held.clone(),
        once,
        tested,
        wide,
        banked,
        spectrum,
        other_core,
    ];
    let chosen = choose(&all, core());
    assert_eq!(chosen.included, vec![held]);
    let why: Vec<(&str, &str)> = chosen
        .left_out
        .iter()
        .map(|(c, w)| (c.name.as_str(), w.as_str()))
        .collect();
    assert_eq!(why[0], ("More level time", SET_ONCE_REASON));
    assert!(SET_ONCE_REASON.contains("every frame") && SET_ONCE_REASON.contains("usable here"));
    assert!(why[1].1.contains("not verified"));
    assert!(why[2].1.contains("single byte"));
    assert!(why[3].1.contains("fixed work RAM"));
    assert!(why[4].1.contains("original Game Boy"));
    assert!(why[5].1.contains("different emulator version"));
    // No core known: nothing is exported.
    assert!(choose(&all, None).included.is_empty());
}

/// The measured format: handler 1, set to value, 8-bit, the address as an
/// offset from 0xC000, the name kept, and always turned off.
#[test]
fn the_file_holds_each_cheat_turned_off_at_its_measured_address() {
    let mut c = gb("Level \"time\" held", KIND_FREEZE, 0xcfe1, 2);
    c.enabled = true; // never carried into the file
    let text = render_cht(&[c]);
    let expect = [
        "cheats = 1",
        "",
        "cheat0_desc = \"Level 'time' held\"",
        "cheat0_code = \"\"",
        "cheat0_enable = \"false\"",
        "cheat0_handler = \"1\"",
        "cheat0_memory_search_size = \"3\"",
        "cheat0_cheat_type = \"1\"",
        "cheat0_value = \"2\"",
        "cheat0_address = \"4065\"",
        "cheat0_address_bit_position = \"0\"",
        "cheat0_big_endian = \"false\"",
    ];
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(&lines[..expect.len()], &expect);
    assert!(!text.contains("enable = \"true\""));
    assert_eq!(render_cht(&[]), "cheats = 0\n\n");
}

#[test]
fn the_file_is_named_after_the_game_file_as_retroarch_looks_for_it() {
    assert_eq!(
        cht_file_name(Path::new("/lib/gb/THE HUMANS.gb")).unwrap(),
        "THE HUMANS.cht"
    );
    assert!(cht_file_name(Path::new("/lib/gb/ odd.gb")).is_err());
    assert!(cht_file_name(Path::new("/lib/gb/odd\u{7}.gb")).is_err());
}

fn target(d: &Path) -> RetroArchTarget {
    let root = d.join("cheats");
    std::fs::create_dir_all(&root).unwrap();
    RetroArchTarget {
        cheat_root: root,
        core_file: None,
    }
}

/// Through the existing installer: written new with a journal into
/// RetroArch's Gambatte folder; the same file again writes nothing; a
/// different file is never replaced.
#[test]
fn the_installer_writes_it_new_and_never_replaces_a_file() {
    let d = tempfile::tempdir().unwrap();
    let t = target(d.path());
    let content = d.path().join("THE HUMANS.gb");
    let cheats = [gb("Level time held", KIND_FREEZE, 0xcfe1, 2)];
    let p = plan(&cheats, &content, &t, core()).unwrap();
    assert_eq!(p.existing, Existing::Absent);
    assert_eq!(p.destination, t.cheat_root.join("Gambatte/THE HUMANS.cht"));
    let source = d.path().join("staged.cht");
    std::fs::write(&source, &p.text).unwrap();
    let data = d.path().join("data");
    let out = install(&p, &source, &"ef".repeat(32), &data, "run-1", 5);
    assert_eq!(
        out.run.entries[0].outcome,
        CheatInstallOutcome::InstalledNew,
        "{:?}",
        out.run.entries[0]
    );
    assert!(out.journal_error.is_none());
    assert!(
        out.journal_path
            .as_ref()
            .is_some_and(|j| j.starts_with(data.join("cheat-install-runs")))
    );
    assert_eq!(std::fs::read_to_string(&p.destination).unwrap(), p.text);

    // The same cheats again: already there, nothing written.
    let again = plan(&cheats, &content, &t, core()).unwrap();
    assert_eq!(again.existing, Existing::Same);

    // Different cheats: the file there is never replaced.
    let more = [
        gb("Level time held", KIND_FREEZE, 0xcfe1, 2),
        gb("Tribesmen held", KIND_FREEZE, 0xc100, 9),
    ];
    let other = plan(&more, &content, &t, core()).unwrap();
    assert_eq!(other.existing, Existing::Different);
    let source2 = d.path().join("staged2.cht");
    std::fs::write(&source2, &other.text).unwrap();
    let out = install(&other, &source2, &"ef".repeat(32), &data, "run-2", 6);
    assert_eq!(
        out.run.entries[0].outcome,
        CheatInstallOutcome::SkippedConflict
    );
    assert_eq!(std::fs::read_to_string(&p.destination).unwrap(), p.text);
}

/// The installer's new per-core folder must be one plain folder name.
#[test]
fn an_unsafe_destination_folder_fails_closed() {
    let d = tempfile::tempdir().unwrap();
    let t = target(d.path());
    let cheats = [gb("Level time held", KIND_FREEZE, 0xcfe1, 2)];
    let p = plan(&cheats, &d.path().join("G.gb"), &t, core()).unwrap();
    let source = d.path().join("staged.cht");
    std::fs::write(&source, &p.text).unwrap();
    let entry = installer_entry(&p, &source, &"ef".repeat(32));
    for folder in ["../x", "a/b", "", ".."] {
        let options = CheatInstallOptions {
            destination_root: t.cheat_root.clone(),
            allow_replace_different: false,
            dry_run: false,
            confirmed: true,
            journal_directory: d.path().join("j"),
            backup_directory: d.path().join("b"),
            run_id: format!("r{}", folder.len()),
            started_at_unix_seconds: 1,
            catalogue_source: "t".into(),
            destination_folder: Some(folder.into()),
        };
        let out = execute_cheat_install_run(std::slice::from_ref(&entry), &options);
        assert_eq!(
            out.run.entries[0].reason_code, "destination_folder_unsafe",
            "{folder}"
        );
    }
    assert!(!p.destination.exists());
    assert!(!d.path().join("x").exists());
}
