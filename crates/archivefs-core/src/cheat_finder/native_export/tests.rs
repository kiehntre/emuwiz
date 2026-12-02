use super::*;
use crate::cheat_finder::cheat_store::KIND_FREEZE;
use crate::patch_manager::CheatInstallOutcome;

fn gb(name: &str, kind: &str, address: u32, value: u32) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        description: String::new(),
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
    let chosen = choose(gb_rule(), &all, core());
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
    assert!(why[3].1.contains("outside the work RAM"));
    assert!(why[4].1.contains("another machine"));
    assert!(why[5].1.contains("different emulator version"));
    // No core known: nothing is exported.
    assert!(choose(gb_rule(), &all, None).included.is_empty());
}

/// The measured format: handler 1, set to value, 8-bit, the address as an
/// offset from 0xC000, the name kept, and always turned off.
#[test]
fn the_file_holds_each_cheat_turned_off_at_its_measured_address() {
    let mut c = gb("Level \"time\" held", KIND_FREEZE, 0xcfe1, 2);
    c.enabled = true; // never carried into the file
    let text = render_cht(gb_rule(), &[c]);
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
    assert_eq!(render_cht(gb_rule(), &[]), "cheats = 0\n\n");
}

#[test]
fn the_file_is_named_after_the_game_file_as_retroarch_looks_for_it() {
    assert_eq!(
        cht_file_name(Path::new("/lib/gb/THE HUMANS.gb")).unwrap(),
        "THE HUMANS.cht"
    );
    // Measured by CALIBURN on RetroArch 1.21.0 (2026-12-02): RetroArch
    // removes the extension twice, so a dot in the game's name shortens
    // the cheat file's name; a name with no other dot is unchanged.
    for (game, cht) in [
        ("Dr. Mario Jr. (USA).nds", "Dr. Mario Jr.cht"),
        (
            "New Super Mario Bros. (USA, Australia).nds",
            "New Super Mario Bros.cht",
        ),
        ("sm64.v64", "sm64.cht"),
        ("Tetris (World).gb", "Tetris (World).cht"),
    ] {
        assert_eq!(
            cht_file_name(&Path::new("/lib").join(game)).unwrap(),
            cht,
            "{game}"
        );
    }
    assert!(cht_file_name(Path::new("/lib/gb/ odd.gb")).is_err());
    assert!(cht_file_name(Path::new("/lib/gb/odd\u{7}.gb")).is_err());
}

fn target(d: &Path) -> RetroArchTarget {
    let root = d.join("cheats");
    std::fs::create_dir_all(&root).unwrap();
    RetroArchTarget {
        rule: crate::cheat_finder::native_export::rule_for(GAME_BOY_PROFILE).unwrap(),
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
    let out = install(
        &p,
        &source,
        &"ef".repeat(32),
        &data,
        "run-1",
        5,
        false,
        &|_| Ok(()),
    )
    .unwrap();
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

    // The same cheats again: nothing to add, the file as it is.
    let again = plan(&cheats, &content, &t, core()).unwrap();
    let m = present(&again);
    assert!(m.additions.is_empty() && m.duplicates.len() == 1);
    assert_eq!(again.text, p.text);

    // Another cheat: never written over the file without `update`.
    let more = [
        gb("Level time held", KIND_FREEZE, 0xcfe1, 2),
        gb("Tribesmen held", KIND_FREEZE, 0xc100, 9),
    ];
    let other = plan(&more, &content, &t, core()).unwrap();
    let source2 = d.path().join("staged2.cht");
    std::fs::write(&source2, &other.text).unwrap();
    let out = install(
        &other,
        &source2,
        &"ef".repeat(32),
        &data,
        "run-2",
        6,
        false,
        &|_| Ok(()),
    )
    .unwrap();
    assert_eq!(
        out.run.entries[0].outcome,
        CheatInstallOutcome::SkippedReplaceNotAllowed
    );
    assert_eq!(std::fs::read_to_string(&p.destination).unwrap(), p.text);
}

fn present(p: &Plan) -> &Merge {
    match &p.existing {
        Existing::Present(m) => m,
        other => panic!("{other:?}"),
    }
}

/// RetroArch's own rewrite of the exported file, as measured in the W8 run.
const REWRITTEN: &str = include_str!("testdata/retroarch-rewrite.cht");

/// The person's own file: RetroArch's layout, a code, a memory cheat that is
/// on, an unknown field and a comment.
const OWN: &str = "# my cheats\r\ncheat0_code = \"010ACFE1\"\r\ncheat0_desc = \"Code\"\r\n\
    cheat0_enable = \"true\"\r\ncheat0_handler = \"0\"\r\n\
    cheat1_address = \"0x20\"\r\ncheat1_cheat_type = \"1\"\r\ncheat1_desc = \"Mine\"\r\n\
    cheat1_enable = \"true\"\r\ncheat1_handler = \"1\"\r\n\
    cheat1_memory_search_size = \"4\"\r\ncheat1_repeat_add_to_address = \"1\"\r\n\
    cheat1_repeat_count = \"3\"\r\ncheat1_value = \"7\"\r\ncheat1_mystery = \"x\"\r\n\
    cheats = \"2\"";

/// W8.1: only the count changes and the new cheats (off) come after; what
/// is there stays, byte for byte.
#[test]
fn an_update_keeps_every_byte_but_the_count_and_appends_new_cheats_turned_off() {
    let new = gb("Level time held", KIND_FREEZE, 0xcfe1, 2);
    let (m, text) = merge(gb_rule(), OWN.as_bytes(), std::slice::from_ref(&new)).unwrap();
    assert_eq!(m.kept, [("Code".into(), true), ("Mine".into(), true)]);
    assert_eq!(m.additions, [new]);
    assert_eq!(m.not_compared, 1);
    let old = OWN.replace("cheats = \"2\"", "cheats = \"3\"");
    let added = text.strip_prefix(old.as_str()).unwrap();
    assert!(added.starts_with("\r\n\r\ncheat2_desc = \"Level time held\"\r\n"));
    assert!(added.contains("cheat2_enable = \"false\"\r\n"));
    assert!(!added.contains("true") && !added.replace("\r\n", "").contains('\n'));
}

/// RetroArch's rewritten file: our cheat is recognised and left on.
#[test]
fn a_file_retroarch_rewrote_is_recognised_and_added_to() {
    let held = gb("Level time held", KIND_FREEZE, 0xcfe1, 2);
    let more = gb("Tribesmen held", KIND_FREEZE, 0xc100, 9);
    let (m, text) = merge(gb_rule(), REWRITTEN.as_bytes(), &[held, more]).unwrap();
    assert_eq!(m.kept, [("Level time held".into(), true)]);
    assert!(m.duplicates[0].1.contains("(on)"), "{:?}", m.duplicates);
    assert_eq!(m.additions.len(), 1);
    assert!(text.contains("cheat0_enable = \"true\"") && text.contains("cheats = \"2\""));
    assert!(text.contains("cheat1_enable = \"false\""));
}

#[test]
fn duplicates_and_conflicts_are_found_and_stay_out() {
    let at = |name: &str, address, value| gb(name, KIND_FREEZE, address, value);
    let wanted = [
        at("Same place", 0xcfe1, 9),
        at("level  TIME held", 0xc300, 1),
        at("Other name", 0xcfe1, 2),
        at("New", 0xc100, 9),
        at("New again", 0xc100, 9),
        at("New but other", 0xc100, 8),
    ];
    let (m, _) = merge(gb_rule(), REWRITTEN.as_bytes(), &wanted).unwrap();
    let names = |l: &[Skipped]| l.iter().map(|(c, _)| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(&m.conflicts),
        ["Same place", "level  TIME held", "New but other"]
    );
    assert_eq!(names(&m.duplicates), ["Other name", "New again"]);
    assert_eq!(m.additions.len(), 1);
    // A wide, repeated cheat covers the places after it too (3 x 2 bytes).
    let (m, _) = merge(
        gb_rule(),
        OWN.as_bytes(),
        &[at("Inside", 0xc025, 1), at("After", 0xc026, 1)],
    )
    .unwrap();
    assert_eq!(names(&m.conflicts), ["Inside"]);
    assert_eq!(m.additions[0].name, "After");
}

#[test]
fn a_file_that_cannot_be_read_with_certainty_is_refused() {
    let new = [gb("New", KIND_FREEZE, 0xc100, 9)];
    for bad in [
        "",
        "cheats = 2\n",
        "hello\n",
        "cheats = 0\ncheats = 1\n",
        "cheats = x\n",
        "cheat0_desc = \"a\"\n",
        "cheats = 1\ncheat0_desc = \"a\n",
        "cheats = 1\ncheat0_enable = \"maybe\"\n",
        "cheats = 1\ncheat0_value = \"1\"\ncheat0_value = \"2\"\n",
        "cheats = 1\ncheat1_desc = \"a\"\n",
        "Cheats = 0\n",
        "#include \"other.cht\"\ncheats = 0\n",
        "\u{feff}cheats = 0\n",
    ] {
        assert!(merge(gb_rule(), bad.as_bytes(), &new).is_err(), "{bad:?}");
    }
    assert!(merge(gb_rule(), b"cheats = 0\n\xff", &new).is_err());
    assert!(merge(gb_rule(), b"cheats = 0\n", &new).is_ok());
}

/// Through the installer: exact backup, replaced, and refused when the file
/// is no longer the previewed one.
#[test]
fn an_update_is_backed_up_and_refused_when_the_file_changed() {
    let d = tempfile::tempdir().unwrap();
    let t = target(d.path());
    let content = d.path().join("G.gb");
    let cheats = [gb("Level time held", KIND_FREEZE, 0xcfe1, 2)];
    let dest = t.cheat_root.join("Gambatte/G.cht");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, OWN).unwrap();
    let data = d.path().join("data");
    let p = plan(&cheats, &content, &t, core()).unwrap();
    let source = d.path().join("staged.cht");
    std::fs::write(&source, &p.text).unwrap();
    let hash = "ef".repeat(32);

    std::fs::write(&dest, format!("{OWN}\r\n")).unwrap();
    let out = install(&p, &source, &hash, &data, "run-1", 5, true, &|_| Ok(())).unwrap();
    assert_eq!(
        out.run.entries[0].outcome,
        CheatInstallOutcome::SkippedDestinationChanged
    );
    assert_eq!(
        std::fs::read_to_string(&dest).unwrap(),
        format!("{OWN}\r\n")
    );

    std::fs::write(&dest, OWN).unwrap();
    let out = install(&p, &source, &hash, &data, "run-2", 6, true, &|_| Ok(())).unwrap();
    let e = &out.run.entries[0];
    assert_eq!(e.outcome, CheatInstallOutcome::ReplacedWithBackup, "{e:?}");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), p.text);
    let backup = &e.backup_path.as_ref().unwrap().display;
    assert_eq!(std::fs::read_to_string(backup).unwrap(), OWN);
}

#[test]
fn a_changed_file_is_described_by_what_changed() {
    let wrote = render_cht(gb_rule(), &[gb("Level time held", KIND_FREEZE, 0xcfe1, 2)]);
    let off = REWRITTEN.replace("\"true\"", "\"false\"");
    let c = describe_change(wrote.as_bytes(), off.as_bytes());
    assert!(
        c.retroarch_like && c.lines[0].contains("only the layout"),
        "{c:?}"
    );
    let c = describe_change(wrote.as_bytes(), REWRITTEN.as_bytes());
    assert!(c.retroarch_like, "{c:?}");
    assert_eq!(c.lines, ["\"Level time held\" was turned on."]);
    // A cheat added by hand, a changed value, a removed cheat.
    let (_, added) = merge(
        gb_rule(),
        wrote.as_bytes(),
        &[gb("Mine", KIND_FREEZE, 0xc200, 1)],
    )
    .unwrap();
    let c = describe_change(wrote.as_bytes(), added.as_bytes());
    assert!(!c.retroarch_like);
    assert_eq!(c.lines, ["\"Mine\" was added."]);
    let c = describe_change(added.as_bytes(), wrote.as_bytes());
    assert_eq!(c.lines, ["\"Mine\" was removed."]);
    let edited = wrote.replace("value = \"2\"", "value = \"3\"");
    let c = describe_change(wrote.as_bytes(), edited.as_bytes());
    assert!(!c.retroarch_like);
    assert_eq!(c.lines, ["\"Level time held\" was changed."]);
    let c = describe_change(wrote.as_bytes(), b"nonsense");
    assert!(!c.retroarch_like && c.lines[0].contains("cannot be read"));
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

fn gb_rule() -> &'static ExportRule {
    rule_for(GAME_BOY_PROFILE).unwrap()
}

/// Stage A: every machine's folder and address, as measured with RetroArch.
#[test]
fn the_core_ram_machines_use_retroarchs_offsets() {
    for (profile, folder, first, last) in [
        (
            "mega-drive-genesis-plus-gx",
            "Genesis Plus GX",
            (0xFF_0000, 1),
            (0xFF_FFFF, 0xFFFE),
        ),
        (
            "mega-drive-picodrive",
            "PicoDrive",
            (0xFF_0000, 1),
            (0xFF_FFFF, 0xFFFE),
        ),
        (
            "snes-snes9x",
            "Snes9x",
            (0x7E_0000, 0),
            (0x7F_FFFF, 0x1_FFFF),
        ),
        (
            "pc-engine-mednafen-pce",
            "Beetle PCE",
            (0x1F_0000, 0),
            (0x1F_1FFF, 0x1FFF),
        ),
        (
            "pc-engine-mednafen-pce-fast",
            "Mednafen PCE Fast",
            (0x1F_0000, 0),
            (0x1F_1FFF, 0x1FFF),
        ),
        (
            "master-system-genesis-plus-gx",
            "Genesis Plus GX",
            (0xC000, 0),
            (0xDFFF, 0x1FFF),
        ),
        (
            "game-gear-genesis-plus-gx",
            "Genesis Plus GX",
            (0xC000, 0),
            (0xDFFF, 0x1FFF),
        ),
    ] {
        let rule = rule_for(profile).unwrap();
        assert_eq!(rule.folder, folder);
        for (address, offset) in [first, last] {
            assert_eq!(rule.cht_address(address), Some(offset), "{profile}");
        }
        for outside in [first.0 - 1, last.0 + 1, 0, u32::MAX] {
            assert_eq!(rule.cht_address(outside), None, "{profile}");
        }
        let mut c = gb("Lives", KIND_FREEZE, first.0, 9);
        c.profile = profile.into();
        let text = render_cht(rule, std::slice::from_ref(&c));
        assert!(text.contains(&format!("cheat0_address = \"{}\"", first.1)));
        assert!(text.contains("cheat0_enable = \"false\""));
        // Another machine's cheat never goes in.
        let chosen = choose(gb_rule(), std::slice::from_ref(&c), None);
        assert!(chosen.included.is_empty());
    }
    // One rule for each binding, and none without a measurement.
    for b in core_ram::BINDINGS {
        assert!(rule_for(b.profile_id).is_some());
    }
    assert_eq!(RULES.len(), core_ram::BINDINGS.len() + 1);
    assert!(rule_for("spectrum-48k-fuse").is_none());
}

/// Stage B demo defect (2026-12-02): Play with cheats renders this file and
/// hands it to the canonical cheat launch. Its entries are RetroArch memory
/// cheats with no code, and the launch must accept them: every entry parses
/// as selectable, without blocking warnings, and is rendered back enabled
/// with its fields intact.
#[test]
fn every_rendered_cheat_is_a_selectable_retroarch_memory_cheat() {
    use crate::patch_manager::{ChtInstallEntry, parse_cht_text, render_cht_file};
    let text = render_cht(
        gb_rule(),
        &[
            gb("Level time held", KIND_FREEZE, 0xcfe1, 2),
            gb("Lives held", KIND_FREEZE, 0xcfe2, 9),
        ],
    );
    let doc = parse_cht_text(&text).unwrap();
    assert_eq!(doc.entries.len(), 2);
    for entry in &doc.entries {
        assert!(entry.is_memory_cheat(), "{entry:?}");
        assert!(entry.is_selectable(), "{:?}", entry.warnings);
        assert!(entry.warnings.is_empty(), "{:?}", entry.warnings);
    }
    let back = ChtInstallEntry::from_entry(&doc.entries[0], true).unwrap();
    let out = render_cht_file(&[back], &[]);
    for line in [
        "cheat0_code = \"\"",
        "cheat0_enable = true",
        "cheat0_handler = \"1\"",
        "cheat0_address = \"4065\"",
        "cheat0_value = \"2\"",
        "cheat0_memory_search_size = \"3\"",
        "cheat0_cheat_type = \"1\"",
    ] {
        assert!(
            out.lines().any(|l| l == line),
            "{line} missing from:\n{out}"
        );
    }
}
