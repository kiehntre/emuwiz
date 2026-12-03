use super::*;
use std::fs;

fn folders(saves: &Path, states: &Path) -> play_protect::SaveFolders {
    play_protect::SaveFolders {
        saves: vec![saves.to_path_buf()],
        states: vec![states.to_path_buf()],
        beside_game: None,
    }
}

fn locate_ok(path: &Path, kind: SaveArtifactType) -> Result<SaveLocation, String> {
    Ok(SaveLocation {
        path: path.to_path_buf(),
        emulator: Some("RetroArch".into()),
        profile: Some("retroarch-native".into()),
        artifact_type: kind,
        provenance: crate::save_snapshots::SaveProvenance::EmulatorProfile,
    })
}

/// Owner 2026-12-02: the Finder offers the player's save (with its clock
/// file), each compatible state, and a new game; only files CHRONOS's
/// inventory accepts are offered, and another game's or emulator's files
/// never are.
#[test]
fn the_players_save_and_states_are_offered_only_through_chronos() {
    let d = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(d.path()).unwrap();
    let saves = base.join("saves");
    let states = base.join("states");
    let core_states = states.join("Gambatte");
    for p in [&saves, &core_states, &base.join("roms")] {
        fs::create_dir_all(p).unwrap();
    }
    let game = base.join("roms/red.gb");
    fs::write(saves.join("red.srm"), b"save").unwrap();
    fs::write(saves.join("red.rtc"), b"clock").unwrap();
    fs::write(saves.join("red.sav"), b"another emulator").unwrap();
    fs::write(saves.join("blue.srm"), b"another game").unwrap();
    fs::write(core_states.join("red.state"), b"s0").unwrap();
    fs::write(core_states.join("red.state2"), b"s2").unwrap();
    fs::write(core_states.join("red.state2.png"), b"thumbnail").unwrap();

    let all = start_choices(
        &folders(&saves, &states),
        "Gambatte",
        &game,
        &locate_ok,
        &state_trust_until_records,
    );
    assert_eq!(
        all.saves
            .iter()
            .map(|c| c.progress.clone())
            .collect::<Vec<_>>(),
        [FinderProgress::Save(vec![
            saves.join("red.srm"),
            saves.join("red.rtc")
        ])]
    );
    let mut shown: Vec<_> = all.states.iter().map(|c| c.shown.clone()).collect();
    shown.sort();
    assert_eq!(
        shown,
        [
            core_states.join("red.state"),
            core_states.join("red.state2")
        ]
    );
    assert!(all.not_offered.is_empty(), "{:?}", all.not_offered);

    // CHRONOS refuses the clock file and one state: neither is offered,
    // and each is named with why.
    let gate = |path: &Path, kind: SaveArtifactType| {
        if path.ends_with("red.rtc") || path.ends_with("red.state2") {
            Err("not in a remembered folder".to_string())
        } else {
            locate_ok(path, kind)
        }
    };
    let some = start_choices(
        &folders(&saves, &states),
        "Gambatte",
        &game,
        &gate,
        &state_trust_until_records,
    );
    assert_eq!(
        some.saves[0].progress,
        FinderProgress::Save(vec![saves.join("red.srm")])
    );
    assert_eq!(some.states.len(), 1);
    assert_eq!(some.not_offered.len(), 2);
    assert!(
        some.not_offered
            .iter()
            .all(|w| w.contains("not in a remembered folder"))
    );

    // The three picks.
    assert_eq!(chosen(&all, &StartPick::NewGame), None);
    assert_eq!(
        chosen(&all, &StartPick::Save(0)),
        Some(all.saves[0].progress.clone())
    );
    assert!(matches!(
        chosen(&all, &StartPick::State(1)),
        Some(FinderProgress::State(_))
    ));
    assert_eq!(chosen(&all, &StartPick::State(9)), None);

    // A game with nothing saved: only a new game.
    let none = start_choices(
        &folders(&saves, &states),
        "Gambatte",
        &base.join("roms/yellow.gb"),
        &locate_ok,
        &state_trust_until_records,
    );
    assert!(none.saves.is_empty() && none.states.is_empty());
}

/// A dot in the game's own name is part of the name, never a file kind.
#[test]
fn a_game_with_a_dot_in_its_name_still_offers_its_save() {
    let d = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(d.path()).unwrap();
    let saves = base.join("saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("Dr. Mario (World).srm"), b"save").unwrap();
    fs::write(saves.join("Dr. Mario (World).state1"), b"state").unwrap();
    let game = base.join("Dr. Mario (World).gb");
    let got = start_choices(
        &folders(&saves, &saves),
        "Gambatte",
        &game,
        &locate_ok,
        &state_trust_until_records,
    );
    assert_eq!(got.saves.len(), 1);
    assert_eq!(got.states.len(), 1);
}

/// CHRONOS's three levels: Verified offered plainly, Unknown with its
/// warning, Incompatible never, with the reason kept.
#[test]
fn a_state_is_offered_by_how_sure_chronos_is_that_it_fits() {
    let d = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(d.path()).unwrap();
    let states = base.join("states");
    fs::create_dir_all(&states).unwrap();
    for n in ["red.state", "red.state1", "red.state2"] {
        fs::write(states.join(n), b"s").unwrap();
    }
    let trust = |p: &Path| match p.file_name().and_then(|n| n.to_str()) {
        Some("red.state") => StateTrust::Verified,
        Some("red.state1") => StateTrust::Unknown(UNKNOWN_STATE.into()),
        _ => StateTrust::Incompatible("made by another core".into()),
    };
    let got = start_choices(
        &folders(&states, &states),
        "Gambatte",
        &base.join("red.gb"),
        &locate_ok,
        &trust,
    );
    let mut trusts: Vec<_> = got
        .states
        .iter()
        .map(|c| c.trust.clone().unwrap())
        .collect();
    trusts.sort_by_key(|t| format!("{t:?}"));
    assert_eq!(
        trusts,
        [
            StateTrust::Unknown(UNKNOWN_STATE.into()),
            StateTrust::Verified
        ]
    );
    assert_eq!(got.not_offered.len(), 1);
    assert!(got.not_offered[0].contains("made by another core"));
    // Today every state is Unknown, never silently Verified.
    assert_eq!(
        state_trust_until_records(&states.join("red.state")),
        StateTrust::Unknown(UNKNOWN_STATE.into())
    );
}

/// Codex P1 (#605): with `savefiles_in_content_dir` on, RetroArch keeps a
/// loose cartridge's save beside the game; the Finder offers it too, from
/// the same folders Play with cheats protects.
#[test]
fn a_save_kept_beside_the_game_is_offered() {
    let d = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(d.path()).unwrap();
    let (saves, states, roms) = (base.join("saves"), base.join("states"), base.join("roms"));
    for p in [&saves, &states, &roms] {
        fs::create_dir_all(p).unwrap();
    }
    let config = base.join("retroarch.cfg");
    fs::write(&config, "savefiles_in_content_dir = \"true\"\n").unwrap();
    let game = roms.join("ps.sms");
    fs::write(roms.join("ps.srm"), b"save").unwrap();
    let folders =
        play_protect::effective_save_folders(&config, &[], &saves, &states, &game).unwrap();
    let got = start_choices(
        &folders,
        "Genesis Plus GX",
        &game,
        &locate_ok,
        &state_trust_until_records,
    );
    assert_eq!(
        got.saves[0].progress,
        FinderProgress::Save(vec![roms.join("ps.srm")])
    );
    // Setting off: not offered (RetroArch would not use it).
    fs::write(&config, "savefiles_in_content_dir = \"false\"\n").unwrap();
    let off = play_protect::effective_save_folders(&config, &[], &saves, &states, &game).unwrap();
    assert!(
        start_choices(
            &off,
            "Genesis Plus GX",
            &game,
            &locate_ok,
            &state_trust_until_records
        )
        .saves
        .is_empty()
    );
}

/// Codex P2 on #626: the production gate lists only inventoried save
/// folders, so it refuses a save beside the game as "not listed". Finder
/// accepts that one refusal for the game's own folder when RetroArch keeps
/// saves there, exactly as Play with cheats does; any other refusal, or a
/// file outside that folder, is still not offered.
#[test]
fn a_save_beside_the_game_is_offered_although_the_inventory_does_not_list_it() {
    let d = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(d.path()).unwrap();
    let (saves, states, roms) = (base.join("saves"), base.join("states"), base.join("roms"));
    for p in [&saves, &states, &roms] {
        fs::create_dir_all(p).unwrap();
    }
    let config = base.join("retroarch.cfg");
    fs::write(&config, "savefiles_in_content_dir = \"true\"\n").unwrap();
    let game = roms.join("ps.sms");
    fs::write(roms.join("ps.srm"), b"save").unwrap();
    fs::write(saves.join("ps.srm"), b"other").unwrap();
    let not_listed = |p: &Path, _: SaveArtifactType| -> Result<SaveLocation, String> {
        Err(format!(
            "{}{}",
            p.display(),
            crate::save_library::pre_cheat::NOT_LISTED
        ))
    };
    let folders =
        play_protect::effective_save_folders(&config, &[], &saves, &states, &game).unwrap();
    let got = start_choices(
        &folders,
        "Genesis Plus GX",
        &game,
        &not_listed,
        &state_trust_until_records,
    );
    assert_eq!(got.saves.len(), 1, "{:?}", got.not_offered);
    assert_eq!(
        got.saves[0].progress,
        FinderProgress::Save(vec![roms.join("ps.srm")])
    );
    // The save folder's file is not beside the game: the refusal stands.
    assert!(
        got.not_offered
            .iter()
            .any(|n| n.contains(&*saves.join("ps.srm").to_string_lossy()))
    );
    // Any other refusal stands, beside the game too.
    let guarded = |_: &Path, _: SaveArtifactType| -> Result<SaveLocation, String> {
        Err("this storage is remote".into())
    };
    assert!(
        start_choices(
            &folders,
            "Genesis Plus GX",
            &game,
            &guarded,
            &state_trust_until_records
        )
        .saves
        .is_empty()
    );
}
