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
