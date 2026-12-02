use super::*;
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
    let saves = d.path().join("saves");
    let states = d.path().join("states");
    let roms = d.path().join("Mega Drive");
    for p in [&saves, &states, &roms, &states.join("Genesis Plus GX")] {
        fs::create_dir_all(p).unwrap();
    }
    let game = roms.join("Sonic.md");
    fs::write(&game, b"rom").unwrap();
    Dirs {
        backups: d.path().join("save-backups"),
        _d: d,
        saves,
        states,
        game,
    }
}

fn local(d: &Dirs) -> Guard {
    let _ = d;
    Guard::default()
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
    std::os::unix::fs::symlink(d.saves.join("Sonic.srm"), d.saves.join("Sonic.rtc")).unwrap();
    let got = save_files(&d.saves, &d.states, "Genesis Plus GX", &d.game);
    assert_eq!(
        got,
        vec![
            d.saves.join("Sonic.srm"),
            d.states.join("Genesis Plus GX/Sonic.state.auto"),
            d.states.join("Genesis Plus GX/Sonic.state2"),
            d.states.join("Sonic.state"),
        ],
        "a link is never followed"
    );
}

#[test]
fn saves_are_backed_up_checked_and_an_unchanged_save_is_not_backed_up_twice() {
    let d = dirs();
    let srm = d.saves.join("Sonic.srm");
    fs::write(&srm, b"battery save").unwrap();
    let files = save_files(&d.saves, &d.states, "Genesis Plus GX", &d.game);
    let folders = [d.saves.clone(), d.states.clone()];
    let first = protect(
        &files,
        "Sonic",
        "RetroArch",
        &d.backups,
        &folders,
        &local(&d),
    )
    .unwrap();
    assert_eq!((first.made.len(), first.reused.len()), (1, 0));
    let b = &first.made[0];
    assert_eq!(b.what, PRE_CHEAT_WHAT);
    assert_eq!(b.source, srm);
    // Save Manager lists it.
    assert_eq!(preserve::list_backups(&d.backups).len(), 1);
    // Unchanged: reused, nothing new.
    let again = protect(
        &files,
        "Sonic",
        "RetroArch",
        &d.backups,
        &folders,
        &local(&d),
    )
    .unwrap();
    assert_eq!((again.made.len(), again.reused.len()), (0, 1));
    assert_eq!(preserve::list_backups(&d.backups).len(), 1);
    // Played on: a new backup; the first one stays.
    fs::write(&srm, b"battery save, later").unwrap();
    let third = protect(
        &files,
        "Sonic",
        "RetroArch",
        &d.backups,
        &folders,
        &local(&d),
    )
    .unwrap();
    assert_eq!((third.made.len(), third.reused.len()), (1, 0));
    assert_eq!(preserve::list_backups(&d.backups).len(), 2);
    assert!(third.summary().contains("1 new"));
}

#[test]
fn a_damaged_earlier_backup_is_never_trusted() {
    let d = dirs();
    let srm = d.saves.join("Sonic.srm");
    fs::write(&srm, b"battery save").unwrap();
    let folders = [d.saves.clone(), d.states.clone()];
    let files = vec![srm.clone()];
    let first = protect(
        &files,
        "Sonic",
        "RetroArch",
        &d.backups,
        &folders,
        &local(&d),
    )
    .unwrap();
    let copy = first.made[0].location.join("content/Sonic.srm");
    fs::write(&copy, b"damaged!!!!!").unwrap();
    let again = protect(
        &files,
        "Sonic",
        "RetroArch",
        &d.backups,
        &folders,
        &local(&d),
    )
    .unwrap();
    assert_eq!(
        (again.made.len(), again.reused.len()),
        (1, 0),
        "a fresh backup instead"
    );
}

#[test]
fn no_save_yet_is_nothing_to_protect_and_a_remote_save_refuses_the_launch() {
    let d = dirs();
    let folders = [d.saves.clone(), d.states.clone()];
    let none = protect(&[], "Sonic", "RetroArch", &d.backups, &folders, &local(&d)).unwrap();
    assert_eq!(none, Protection::default());
    assert!(none.summary().contains("nothing to back up"));
    let srm = d.saves.join("Sonic.srm");
    fs::write(&srm, b"battery save").unwrap();
    let point = d.saves.display().to_string().replace(' ', "\\040");
    let table =
        format!("1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {point} rw - nfs4 host:/x rw\n");
    let remote = Guard {
        fixed: Some(Mounts::parse(table.as_bytes())),
    };
    let e = protect(&[srm], "Sonic", "RetroArch", &d.backups, &folders, &remote).unwrap_err();
    assert!(e.contains("could not be backed up"), "{e}");
}

#[test]
fn play_folders_follow_retroarchs_own_sorting_and_refuse_what_cannot_be_proven() {
    let d = tempfile::tempdir().unwrap();
    let cfg = d.path().join("retroarch.cfg");
    let game = Path::new("/games/Mega Drive/Sonic.md");
    let saves = Path::new("/home/p/saves");
    let states = Path::new("/home/p/states");
    let run = |text: &str| {
        fs::write(&cfg, text).unwrap();
        play_saves(&cfg, Some(saves), Some(states), "Genesis Plus GX", game)
    };
    let flat = run("savefile_directory = \"~/saves\"\n").unwrap();
    assert_eq!(
        (flat.saves.as_path(), flat.states.as_path()),
        (saves, states)
    );
    let sorted = run(
        "sort_savefiles_enable = \"true\"\nsort_savestates_enable = \"true\"\n\
         sort_savestates_by_content_enable = \"true\"\n",
    )
    .unwrap();
    assert_eq!(sorted.saves, saves.join("Genesis Plus GX"));
    assert_eq!(sorted.states, states.join("Mega Drive/Genesis Plus GX"));
    for bad in [
        "#include \"/other.cfg\"\n",
        "savefiles_in_content_dir = \"true\"\n",
        "sort_savefiles_enable = \"true\"\nsort_savefiles_enable = \"false\"\n",
    ] {
        assert!(run(bad).is_err(), "{bad}");
    }
    fs::write(&cfg, "").unwrap();
    assert!(play_saves(&cfg, None, Some(states), "Genesis Plus GX", game).is_err());
    assert!(play_saves(&cfg, Some(saves), Some(states), "../x", game).is_ok());
    fs::write(&cfg, "sort_savefiles_enable = \"true\"\n").unwrap();
    assert!(play_saves(&cfg, Some(saves), Some(states), "../x", game).is_err());
}
