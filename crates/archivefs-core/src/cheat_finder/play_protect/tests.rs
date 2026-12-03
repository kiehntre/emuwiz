use super::*;
use crate::memory_card_inventory::restore_guard::ProcScanQuiescence;
use crate::save_library::storage::Mounts;

struct Dirs {
    _d: tempfile::TempDir,
    saves: PathBuf,
    states: PathBuf,
    backups: PathBuf,
    game: PathBuf,
}

fn dirs() -> Dirs {
    let d = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(d.path()).unwrap();
    let saves = base.join("saves");
    let states = base.join("states");
    let roms = base.join("Mega Drive");
    for p in [&saves, &states, &roms, &states.join("Genesis Plus GX")] {
        fs::create_dir_all(p).unwrap();
    }
    let game = roms.join("Sonic.md");
    fs::write(&game, b"rom").unwrap();
    Dirs {
        backups: base.join("snapshots"),
        _d: d,
        saves,
        states,
        game,
    }
}

fn flat(d: &Dirs) -> SaveFolders {
    SaveFolders {
        saves: vec![d.saves.clone()],
        states: vec![d.states.clone()],
        beside_game: None,
    }
}

#[test]
fn saves_kept_beside_the_game_are_found_as_retroarchs_settings_and_overrides_say() {
    let d = dirs();
    let config = d.saves.parent().unwrap().join("retroarch.cfg");
    let core_override = d.saves.parent().unwrap().join("Genesis Plus GX.cfg");
    let folders = |overrides: &[PathBuf]| {
        effective_save_folders(&config, overrides, &d.saves, &d.states, &d.game)
    };
    // RetroArch's default: neither kind beside the game.
    fs::write(&config, "video_driver = \"vulkan\"\n").unwrap();
    assert_eq!(folders(&[]).unwrap(), flat(&d));
    // Saves and states beside the game in the main settings. A core override
    // turning states off does not count: Play with cheats runs with
    // overrides off, so any file turning a kind on adds the game's folder.
    fs::write(
        &config,
        "\u{feff}savefiles_in_content_dir = \"true\"\nsavestates_in_content_dir = \"true\"\n",
    )
    .unwrap();
    fs::write(&core_override, "savestates_in_content_dir = \"false\"\n").unwrap();
    let got = folders(std::slice::from_ref(&core_override)).unwrap();
    let beside = d.game.parent().unwrap().to_path_buf();
    assert_eq!(got.saves, vec![d.saves.clone(), beside.clone()]);
    assert_eq!(got.states, vec![d.states.clone(), beside.clone()]);
    assert_eq!(got.beside_game, Some(beside.clone()));
    fs::write(beside.join("Sonic.srm"), b"beside").unwrap();
    assert!(
        save_files(&got, "Genesis Plus GX", &d.game)
            .unwrap()
            .contains(&beside.join("Sonic.srm"))
    );
    fs::write(&config, "savefiles_in_content_dir = \"false\"\n").unwrap();
    fs::write(&core_override, "savestates_in_content_dir = \"true\"\n").unwrap();
    let got = folders(std::slice::from_ref(&core_override)).unwrap();
    assert_eq!(got.saves, vec![d.saves.clone()]);
    assert_eq!(got.states, vec![d.states.clone(), beside.clone()]);
    // Settings that include others, or cannot be read, prove nothing.
    fs::write(&core_override, "#include \"/elsewhere.cfg\"\n").unwrap();
    assert!(folders(std::slice::from_ref(&core_override)).is_err());
    assert!(folders(&[d.saves.join("missing.cfg")]).is_err());
}

#[test]
fn only_this_games_saves_and_states_are_found_flat_or_sorted() {
    let d = dirs();
    for f in [
        d.saves.join("Sonic.srm"),
        d.states.join("Sonic.state"),
        d.states.join("Genesis Plus GX/Sonic.state2"),
        d.states.join("Genesis Plus GX/Sonic.state.auto"),
        // Not this game's, or not a save.
        d.saves.join("Sonic 2.srm"),
        d.saves.join("Sonic.srm.bak"),
        d.states.join("Sonic.state1.png"),
        d.states.join("Other.state"),
    ] {
        fs::write(&f, b"x").unwrap();
    }
    let got = save_files(&flat(&d), "Genesis Plus GX", &d.game).unwrap();
    assert_eq!(
        got,
        vec![
            d.saves.join("Sonic.srm"),
            d.states.join("Genesis Plus GX/Sonic.state.auto"),
            d.states.join("Genesis Plus GX/Sonic.state2"),
            d.states.join("Sonic.state"),
        ]
    );
}

#[test]
fn a_linked_or_unreadable_save_or_too_many_refuse_instead_of_leaving_one_out() {
    let d = dirs();
    let files = |d: &Dirs| save_files(&flat(d), "Genesis Plus GX", &d.game);
    // Game.srm -> another file in the save folder: refused, never followed.
    fs::write(d.saves.join("elsewhere.bin"), b"x").unwrap();
    std::os::unix::fs::symlink(d.saves.join("elsewhere.bin"), d.saves.join("Sonic.srm")).unwrap();
    let e = files(&d).unwrap_err();
    assert!(e.contains("Sonic.srm") && e.contains("link"), "{e}");
    fs::remove_file(d.saves.join("Sonic.srm")).unwrap();
    // A folder named like a state is not a plain file either.
    fs::create_dir(d.states.join("Sonic.state")).unwrap();
    assert!(files(&d).unwrap_err().contains("not a plain file"));
    fs::remove_dir(d.states.join("Sonic.state")).unwrap();
    // More matches than are backed up: refused, not cut short.
    for n in 0..=MAX_FILES {
        let name = format!("Sonic.state{n}");
        let dir = if n % 2 == 0 {
            d.states.clone()
        } else {
            d.states.join("Genesis Plus GX")
        };
        if name.len() <= "Sonic.state".len() + 3 {
            fs::write(dir.join(name), b"s").unwrap();
        }
    }
    fs::write(d.states.join("Sonic.state.auto"), b"s").unwrap();
    fs::write(d.states.join("Sonic.state"), b"s").unwrap();
    assert!(files(&d).unwrap_err().contains("more than"));
}

/// No emulator running (a fake process table).
fn closed(d: &Dirs) -> ProcScanQuiescence {
    let root = d.saves.parent().unwrap().join("proc");
    let p = root.join("10");
    fs::create_dir_all(p.join("fd")).unwrap();
    fs::write(p.join("comm"), "bash\n").unwrap();
    fs::write(p.join("cmdline"), b"/bin/bash\0").unwrap();
    fs::write(p.join("status"), "State:\tS (sleeping)\n").unwrap();
    ProcScanQuiescence::with_root(root)
}

/// RetroArch running (a fake process table).
fn running(d: &Dirs) -> ProcScanQuiescence {
    let root = d.saves.parent().unwrap().join("proc-ra");
    let p = root.join("20");
    fs::create_dir_all(p.join("fd")).unwrap();
    fs::write(p.join("comm"), "retroarch\n").unwrap();
    fs::write(p.join("cmdline"), b"/usr/bin/retroarch\0").unwrap();
    fs::write(p.join("status"), "State:\tS (sleeping)\n").unwrap();
    ProcScanQuiescence::with_root(root)
}

const SHA: &str = "aa11";

/// What the Saves page would say for a file (production asks the inventory).
fn locate(path: &Path, kind: SaveArtifactType) -> Result<SaveLocation, String> {
    Ok(SaveLocation {
        path: path.to_path_buf(),
        emulator: Some("RetroArch".into()),
        profile: Some("retroarch-native".into()),
        artifact_type: kind,
        provenance: crate::save_snapshots::SaveProvenance::EmulatorProfile,
    })
}

#[test]
fn saves_and_states_become_pre_cheat_snapshots_and_an_unchanged_save_is_reused() {
    let d = dirs();
    fs::write(d.saves.join("Sonic.srm"), b"battery save").unwrap();
    fs::write(d.states.join("Sonic.state"), b"a state").unwrap();
    let files = save_files(&flat(&d), "Genesis Plus GX", &d.game).unwrap();
    let root = &d.backups;
    let p = |obs: &ProcScanQuiescence| {
        protect(
            &files,
            SHA,
            Some("Mega Drive".into()),
            root,
            &Guard::default(),
            obs,
            &locate,
        )
    };
    let first = p(&closed(&d)).unwrap();
    assert_eq!((first.made, first.reused), (2, 0));
    // The Saves page lists them under this game, as pre-cheat snapshots.
    let listing = crate::save_snapshots::history::list_snapshots(root);
    assert_eq!(listing.snapshots.len(), 2);
    assert!(listing.snapshots.iter().all(pre_cheat::is_pre_cheat));
    assert!(
        listing
            .snapshots
            .iter()
            .all(|s| s.manifest.game_identity.as_deref() == Some("LooseRomSha256:aa11"))
    );
    let again = p(&closed(&d)).unwrap();
    assert_eq!((again.made, again.reused), (0, 2));
    fs::write(d.saves.join("Sonic.srm"), b"battery save, later").unwrap();
    let third = p(&closed(&d)).unwrap();
    assert_eq!((third.made, third.reused), (1, 1));
    assert!(third.summary().contains("1 new"));
}

#[test]
fn no_save_yet_is_nothing_to_protect_and_a_running_emulator_or_remote_save_refuses() {
    let d = dirs();
    let none = protect(
        &[],
        SHA,
        None,
        &d.backups,
        &Guard::default(),
        &closed(&d),
        &locate,
    )
    .unwrap();
    assert_eq!(none, Protection::default());
    assert!(none.summary().contains("nothing to back up"));
    let srm = d.saves.join("Sonic.srm");
    fs::write(&srm, b"battery save").unwrap();
    let e = protect(
        std::slice::from_ref(&srm),
        SHA,
        None,
        &d.backups,
        &Guard::default(),
        &running(&d),
        &locate,
    )
    .unwrap_err();
    assert!(e.contains("could not be backed up"), "{e}");
    let point = d.saves.display().to_string().replace(' ', "\\040");
    let table =
        format!("1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {point} rw - nfs4 host:/x rw\n");
    let remote = Guard {
        fixed: Some(Mounts::parse(table.as_bytes())),
    };
    let e = protect(
        std::slice::from_ref(&srm),
        SHA,
        None,
        &d.backups,
        &remote,
        &closed(&d),
        &locate,
    )
    .unwrap_err();
    assert!(e.contains("could not be backed up"), "{e}");
    // A file the Saves page does not list (or lists twice) is refused.
    let unknown = |_: &Path, _: SaveArtifactType| Err::<SaveLocation, _>("no record".to_string());
    let e = protect(
        &[srm],
        SHA,
        None,
        &d.backups,
        &Guard::default(),
        &closed(&d),
        &unknown,
    )
    .unwrap_err();
    assert!(e.contains("could not be backed up"), "{e}");
    assert!(
        crate::save_snapshots::history::list_snapshots(&d.backups)
            .snapshots
            .is_empty()
    );
}
