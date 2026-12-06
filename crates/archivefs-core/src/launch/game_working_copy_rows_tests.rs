use super::*;
use crate::launch::execution::tests::staging_serial;
use std::fs;

fn no_history(_: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(Vec::new())
}

struct Game {
    _dir: tempfile::TempDir,
    root: PathBuf,
    /// The library row.
    row: PathBuf,
    /// The file the row leads to (the row itself unless linked).
    real: PathBuf,
}

fn ordinary(name: &str, bytes: &[u8]) -> Game {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("library");
    fs::create_dir(&library).unwrap();
    let row = library.join(name);
    fs::write(&row, bytes).unwrap();
    Game {
        root: dir.path().join("game-working"),
        real: row.clone(),
        row,
        _dir: dir,
    }
}

fn linked(name: &str, bytes: &[u8]) -> Game {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("library");
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&library).unwrap();
    fs::create_dir(&elsewhere).unwrap();
    let real = elsewhere.join("0001.bin.adf");
    fs::write(&real, bytes).unwrap();
    let row = library.join(name);
    std::os::unix::fs::symlink(&real, &row).unwrap();
    Game {
        root: dir.path().join("game-working"),
        row,
        real,
        _dir: dir,
    }
}

impl Game {
    fn keep(&self, emulator: &str) -> Result<KeptDisk, KeptRefusal> {
        keep_disk_for_row(&self.root, &self.row, &self.real, emulator, &no_history)
    }

    fn status(&self) -> RowKeptStatus {
        kept_status_for_row(&self.root, &self.row, &self.real, &no_history)
    }

    /// Every file under the kept-copies root with its bytes, links aside.
    fn everything_kept(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let kind = entry.file_type().unwrap();
                if kind.is_dir() {
                    walk(&entry.path(), found);
                } else if kind.is_file() {
                    found.push((entry.path(), fs::read(entry.path()).unwrap()));
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.root, &mut found);
        found.sort();
        found
    }
}

#[test]
fn an_ordinary_games_save_is_there_at_the_next_start_and_the_original_is_unchanged() {
    let _serial = staging_serial();
    let game = ordinary("Game.adf", &[0x41; 4096]);
    assert_eq!(game.status(), RowKeptStatus::NoCopyYet);

    let first = game.keep("Amiberry").unwrap();
    assert!(first.disk.starts_with(&game.root));
    assert_eq!(fs::read(&first.handed).unwrap(), [0x41; 4096]);
    // The game saves onto the disk it was given.
    fs::write(&first.handed, b"progress on the disk").unwrap();

    let second = game.keep("Amiberry").unwrap();
    assert_eq!(second, first);
    assert_eq!(fs::read(&second.handed).unwrap(), b"progress on the disk");
    assert_eq!(fs::read(&game.row).unwrap(), [0x41; 4096]);
    assert_eq!(
        game.status(),
        RowKeptStatus::Kept {
            folder: first.folder.clone(),
            disk: first.disk.clone(),
        }
    );
}

#[test]
fn a_linked_games_save_is_kept_and_neither_the_link_nor_its_target_is_written() {
    let _serial = staging_serial();
    let game = linked("Game.adf", &[0x42; 4096]);
    let target_before = fs::metadata(&game.real).unwrap();

    let first = game.keep("Amiberry").unwrap();
    fs::write(&first.handed, b"saved").unwrap();
    let second = game.keep("Amiberry").unwrap();

    assert_eq!(fs::read(&second.handed).unwrap(), b"saved");
    assert_eq!(fs::read(&game.real).unwrap(), [0x42; 4096]);
    let target_after = fs::metadata(&game.real).unwrap();
    assert_eq!(
        target_after.modified().unwrap(),
        target_before.modified().unwrap()
    );
    assert_eq!(fs::read_link(&game.row).unwrap(), game.real);
    // The folder is found again by the library row, not only by the target.
    let note = read_row_note(&first.folder).unwrap();
    assert_eq!(note.row, game.row);
    assert_eq!(note.original, game.real);
    assert_eq!(note.size, 4096);
    // The folder's notes name the library row the player sees as well as the
    // file it leads to, so the Saves page shows the kept disk and its
    // backups under the library game.
    let played = crate::launch::game_working_copy::played_from(&first.folder);
    assert!(played.contains(&game.row), "{played:?}");
    assert!(played.contains(&game.real), "{played:?}");
    // One game, one file: nobody to share with.
    assert_eq!(
        shared_with_rows(&first.folder, &game.row, &game.real),
        Vec::<PathBuf>::new()
    );
}

#[test]
fn two_library_games_that_lead_to_the_same_file_share_one_saved_disk_and_each_page_names_the_other()
{
    let _serial = staging_serial();
    let game = linked("Game.adf", &[0x42; 4096]);
    // A second library game linked to the same file.
    let other_row = game.row.with_file_name("Game (alternate name).adf");
    std::os::unix::fs::symlink(&game.real, &other_row).unwrap();
    let keep_other =
        || keep_disk_for_row(&game.root, &other_row, &game.real, "Amiberry", &no_history).unwrap();

    let first = game.keep("Amiberry").unwrap();
    fs::write(&first.handed, b"saved in the first game").unwrap();
    let second = keep_other();

    // One kept disk: what was saved in one game is there in the other.
    assert_eq!(second.folder, first.folder);
    assert_eq!(second.disk, first.disk);
    assert_eq!(
        fs::read(&second.handed).unwrap(),
        b"saved in the first game"
    );
    // Each game's page names the other, and the Saves page finds the folder
    // under either library game.
    assert_eq!(
        shared_with_rows(&first.folder, &game.row, &game.real),
        vec![other_row.clone()]
    );
    assert_eq!(
        shared_with_rows(&first.folder, &other_row, &game.real),
        vec![game.row.clone()]
    );
    let played = crate::launch::game_working_copy::played_from(&first.folder);
    assert!(played.contains(&game.row) && played.contains(&other_row));
    // Playing the first game again still finds the shared disk.
    assert_eq!(game.keep("Amiberry").unwrap().disk, first.disk);
    assert_eq!(fs::read(&game.real).unwrap(), [0x42; 4096]);
}

#[test]
fn the_emulator_is_given_a_name_emuwiz_made_never_the_library_files() {
    let _serial = staging_serial();
    let game = ordinary("-config=evil --fullscreen.dsk", &[0x43; 2048]);
    let kept = game.keep("Caprice32").unwrap();
    assert_eq!(kept.handed.file_name().unwrap(), "disk.dsk");
    assert!(!kept.handed.to_string_lossy().contains("evil"));
    assert!(kept.handed.starts_with(game.root.join("by-name")));

    let odd = ordinary("Game.a very long extension", &[0x44; 2048]);
    assert_eq!(
        odd.keep("Atari800").unwrap().handed.file_name().unwrap(),
        "disk.img"
    );
}

/// GitHub run 47489333104: an .xfd catalogued under another name reached
/// Atari800 as `disk.dat`. The emulator chooses its loader by the name it is
/// given, so the type the launcher verified wins over the library file's name.
#[test]
fn the_emulator_is_given_the_verified_media_type_whatever_the_library_file_is_called() {
    let _serial = staging_serial();
    let game = ordinary("Not an Atari 5200 title.dat", &[0x45; 2048]);
    let keep = |kind| {
        keep_disk_for_row_as(
            &game.root,
            &game.row,
            &game.real,
            "Atari800",
            &no_history,
            kind,
        )
        .unwrap()
    };
    let kept = keep(Some("xfd"));
    assert_eq!(kept.handed.file_name().unwrap(), "disk.xfd");
    assert_eq!(fs::read_link(&kept.handed).unwrap(), kept.disk);
    // The same kept disk, not a second copy, whatever it is handed over as.
    assert_eq!(keep(Some("XFD")).handed, kept.handed);
    assert_eq!(keep(None).disk, kept.disk);
    assert_eq!(keep(None).handed.file_name().unwrap(), "disk.dat");
    // A type that is not a short plain extension is never put in a name.
    assert_eq!(keep(Some("../x")).handed.file_name().unwrap(), "disk.dat");
    assert_eq!(fs::read(&game.real).unwrap(), [0x45; 2048]);
}

#[test]
fn the_row_note_is_a_note_and_lists_every_emulator_that_played_the_folder() {
    let _serial = staging_serial();
    let game = ordinary("Game.adf", &[0x45; 4096]);
    let kept = game.keep("Amiberry").unwrap();
    game.keep("FS-UAE").unwrap();
    game.keep("Amiberry").unwrap();

    let note = read_row_note(&kept.folder).unwrap();
    assert_eq!(note.emulators, ["Amiberry", "FS-UAE"]);
    assert_eq!(note.copy, "Game.adf");
    assert_eq!(note.sha256.len(), 64);
    assert!(kept.folder.ends_with(&note.sha256[..24]));
    assert!(is_note(&kept.folder.join(ROW_NOTE)));
    // The note is never taken for the disk.
    assert_eq!(single_disk(&kept.folder), Some(kept.disk));
}

#[test]
fn a_changed_original_does_not_start_while_the_saved_disk_holds_progress() {
    let _serial = staging_serial();
    let game = ordinary("Game.adf", &[0x46; 4096]);
    let first = game.keep("Amiberry").unwrap();
    fs::write(&first.handed, b"hours of progress").unwrap();
    fs::write(&game.row, [0x47; 4096]).unwrap();
    let before = game.everything_kept();

    let refusal = game.keep("Amiberry").unwrap_err();
    assert!(
        matches!(&refusal, KeptRefusal::OriginalChanged { folder, .. } if *folder == first.folder),
        "{refusal:?}"
    );
    assert!(refusal.reason().contains("has not been touched"));
    assert_eq!(
        game.status(),
        RowKeptStatus::OriginalChanged {
            folder: first.folder.clone(),
            disk: first.disk.clone(),
        }
    );
    // Refusing and looking changed nothing at all.
    assert_eq!(game.everything_kept(), before);
    assert_eq!(fs::read(&game.row).unwrap(), [0x47; 4096]);
}

#[test]
fn keep_my_saved_disk_keeps_playing_the_saved_disk() {
    let _serial = staging_serial();
    let game = ordinary("Game.adf", &[0x48; 4096]);
    let first = game.keep("Amiberry").unwrap();
    fs::write(&first.handed, b"hours of progress").unwrap();
    fs::write(&game.row, [0x49; 4096]).unwrap();

    keep_saved_for_row(&game.root, &game.row, &game.real, &no_history).unwrap();

    let again = game.keep("Amiberry").unwrap();
    assert_eq!(again.disk, first.disk);
    assert_eq!(fs::read(&again.handed).unwrap(), b"hours of progress");
    assert_eq!(fs::read(&game.row).unwrap(), [0x49; 4096]);
    assert!(matches!(game.status(), RowKeptStatus::Kept { .. }));
    // Asked once: there is nothing left to choose.
    assert!(keep_saved_for_row(&game.root, &game.row, &game.real, &no_history).is_err());
}

#[test]
fn start_again_plays_the_new_original_and_the_earlier_saved_disk_stays_kept() {
    let _serial = staging_serial();
    let game = ordinary("Game.adf", &[0x4a; 4096]);
    let first = game.keep("Amiberry").unwrap();
    fs::write(&first.handed, b"hours of progress").unwrap();
    fs::write(&game.row, [0x4b; 4096]).unwrap();

    let said = start_again_for_row(&game.root, &game.row, &game.real, &no_history).unwrap();
    assert!(said.contains("was not changed"), "{said}");

    let fresh = game.keep("Amiberry").unwrap();
    assert_ne!(fresh.folder, first.folder);
    assert_eq!(fs::read(&fresh.handed).unwrap(), [0x4b; 4096]);
    // One folder, one current copy: the earlier disk is where it was, whole.
    assert_eq!(fs::read(&first.disk).unwrap(), b"hours of progress");
    assert!(read_row_note(&first.folder).is_some());
    assert_eq!(
        read_row_note(&fresh.folder).unwrap().started_again_from,
        [first.folder.file_name().unwrap().to_str().unwrap()]
    );
}

#[test]
fn a_changed_original_with_no_progress_on_the_old_disk_just_starts() {
    let _serial = staging_serial();
    let game = ordinary("Game.adf", &[0x4c; 4096]);
    let first = game.keep("Amiberry").unwrap();
    fs::write(&game.row, [0x4d; 4096]).unwrap();

    let fresh = game.keep("Amiberry").unwrap();
    assert_ne!(fresh.folder, first.folder);
    assert_eq!(fs::read(&fresh.handed).unwrap(), [0x4d; 4096]);
    assert_eq!(fs::read(&first.disk).unwrap(), [0x4c; 4096]);
}

#[test]
fn a_link_pointed_at_another_file_is_a_changed_original_too() {
    let _serial = staging_serial();
    let mut game = linked("Game.adf", &[0x4e; 4096]);
    let first = game.keep("Amiberry").unwrap();
    fs::write(&first.handed, b"saved").unwrap();

    let other = game.real.with_file_name("0002.bin.adf");
    fs::write(&other, [0x4f; 4096]).unwrap();
    fs::remove_file(&game.row).unwrap();
    std::os::unix::fs::symlink(&other, &game.row).unwrap();
    game.real = other;

    assert!(matches!(
        game.keep("Amiberry"),
        Err(KeptRefusal::OriginalChanged { .. })
    ));
    assert_eq!(fs::read(&first.disk).unwrap(), b"saved");
}

#[test]
fn a_game_file_that_cannot_be_read_is_reported_and_nothing_is_made() {
    let _serial = staging_serial();
    let game = ordinary("Game.adf", &[0x50; 4096]);
    fs::remove_file(&game.row).unwrap();
    assert!(matches!(game.status(), RowKeptStatus::Unavailable(_)));
    assert!(matches!(game.keep("Amiberry"), Err(KeptRefusal::Other(_))));
    assert!(!game.root.exists());
}

/// Review F3 of #776: a page refresh holds the original's digest for the
/// unchanged file, and a changed original is noticed all the same.
#[test]
fn a_held_refresh_shows_what_a_fresh_look_shows_and_notices_a_change() {
    let _serial = staging_serial();
    let game = ordinary("Game.adf", &[0x48; 4096]);
    let held = || kept_status_for_row_held(&game.root, &game.row, &game.real, &no_history);
    let first = game.keep("Amiberry").unwrap();
    fs::write(&first.handed, b"hours of progress").unwrap();
    assert_eq!(held(), game.status());
    assert_eq!(held(), game.status());
    // Same size, new content: the file's change time moves, so it is read again.
    fs::write(&game.row, [0x49; 4096]).unwrap();
    assert_eq!(
        held(),
        RowKeptStatus::OriginalChanged {
            folder: first.folder.clone(),
            disk: first.disk.clone(),
        }
    );
    assert_eq!(held(), game.status());
}
