use super::*;

fn export<'a>(
    source: &'a Path,
    folder: &'a Path,
    name: &'a OsStr,
    backups: &'a Path,
) -> SaveExport<'a> {
    SaveExport {
        source,
        folder,
        file_name: name,
        game_folder: None,
        allow_game_folder: false,
        protected: &[],
        replace: false,
        backup_root: backups,
        emulator: "Test",
        closed: &|_| Ok(()),
    }
}

#[test]
fn only_a_plain_file_name_is_written_and_a_link_is_never_followed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("save.srm");
    fs::write(&source, b"save").unwrap();
    let folder = dir.path().join("out");
    let backups = dir.path().join("backups");
    for bad in ["../escape.srm", "a/b.srm", ""] {
        assert!(
            matches!(
                export_save_to(&export(&source, &folder, OsStr::new(bad), &backups)),
                Err(ExportStopped::Refused(_))
            ),
            "{bad}"
        );
    }
    fs::create_dir_all(&folder).unwrap();
    let elsewhere = dir.path().join("elsewhere");
    fs::write(&elsewhere, b"keep").unwrap();
    std::os::unix::fs::symlink(&elsewhere, folder.join("Game.srm")).unwrap();
    let mut request = export(&source, &folder, OsStr::new("Game.srm"), &backups);
    request.replace = true;
    assert!(matches!(
        export_save_to(&request),
        Err(ExportStopped::Refused(_))
    ));
    assert_eq!(fs::read(&elsewhere).unwrap(), b"keep");
    let leftovers: Vec<_> = fs::read_dir(&folder).unwrap().collect();
    assert_eq!(leftovers.len(), 1, "no temporary file is left behind");
}

#[test]
fn the_chosen_folder_is_remembered_per_emulator() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(remembered_folder(dir.path(), "Snes9x"), None);
    remember_folder(dir.path(), "Snes9x", Path::new("/saves/a")).unwrap();
    remember_folder(dir.path(), "Stella", Path::new("/saves/b")).unwrap();
    remember_folder(dir.path(), "Snes9x", Path::new("/saves/c")).unwrap();
    assert_eq!(
        remembered_folder(dir.path(), "Snes9x"),
        Some(PathBuf::from("/saves/c"))
    );
    assert_eq!(
        remembered_folder(dir.path(), "Stella"),
        Some(PathBuf::from("/saves/b"))
    );
}

#[test]
fn a_file_is_replaced_only_while_closed_and_unchanged_since_its_backup() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("save.srm");
    fs::write(&source, b"exported").unwrap();
    let folder = dir.path().join("out");
    let backups = dir.path().join("backups");
    fs::create_dir_all(&folder).unwrap();
    let target = folder.join("Game.srm");
    fs::write(&target, b"standalone").unwrap();
    let name = OsStr::new("Game.srm");

    let running = |_: &Path| Err("Snes9x is running.".to_string());
    let mut request = export(&source, &folder, name, &backups);
    request.replace = true;
    request.closed = &running;
    assert!(matches!(
        export_save_to(&request),
        Err(ExportStopped::Refused(_))
    ));
    assert_eq!(fs::read(&target).unwrap(), b"standalone");

    // The emulator saves while the backup is made: the second check sees it.
    let calls = std::cell::Cell::new(0);
    let saves_meanwhile = |path: &Path| {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            fs::write(path, b"newer progress").unwrap();
        }
        Ok(())
    };
    request.closed = &saves_meanwhile;
    let Err(ExportStopped::Refused(why)) = export_save_to(&request) else {
        panic!("refused")
    };
    assert!(why.contains("changed while"), "{why}");
    assert_eq!(fs::read(&target).unwrap(), b"newer progress");

    request.closed = &|_| Ok(());
    assert!(matches!(
        export_save_to(&request),
        Ok(ExportDone::Replaced { .. })
    ));
    assert_eq!(fs::read(&target).unwrap(), b"exported");
}

#[test]
fn a_new_file_is_added_without_a_hard_link() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("save.srm");
    fs::write(&source, b"exported").unwrap();
    let folder = dir.path().join("out");
    let backups = dir.path().join("backups");
    let request = export(&source, &folder, OsStr::new("Game.srm"), &backups);
    assert_eq!(
        export_save_to(&request),
        Ok(ExportDone::Written(folder.join("Game.srm")))
    );
    let meta = fs::metadata(folder.join("Game.srm")).unwrap();
    assert_eq!(
        std::os::unix::fs::MetadataExt::nlink(&meta),
        1,
        "no second name"
    );
    assert_eq!(
        export_save_to(&request),
        Err(ExportStopped::Exists(folder.join("Game.srm")))
    );
}
