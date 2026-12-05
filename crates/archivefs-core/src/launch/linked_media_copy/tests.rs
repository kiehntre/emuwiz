use super::*;
use std::fs;
use std::os::unix::fs::symlink;

/// `store/` holds the originals, `library/` the links, `data/` the copies.
struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: MediaCopyStore,
}

fn scratch() -> Scratch {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["store", "library"] {
        fs::create_dir(root.join(folder)).unwrap();
    }
    Scratch {
        store: MediaCopyStore::at(root.join("data/linked-media")),
        root,
        _dir: dir,
    }
}

impl Scratch {
    fn original(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join("store").join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn link(&self, name: &str, to: &Path) -> PathBuf {
        let path = self.root.join("library").join(name);
        symlink(to, &path).unwrap();
        path
    }

    fn open(&self, row: &Path, real: &Path) -> Result<MediaCopy, CopyRefusal> {
        self.store.open(row, &OriginalFile::inspect(real).unwrap())
    }

    fn folders(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.store.root())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

fn journal_of(copy: &MediaCopy) -> String {
    fs::read_to_string(copy.folder.join("journal.log")).unwrap()
}

#[test]
fn a_save_made_in_one_session_is_there_in_the_next_and_the_original_is_unchanged() {
    let s = scratch();
    let real = s.original("Real (1990).adf", b"disk");
    let row = s.link("Game.adf", &real);
    let before = fs::metadata(&real).unwrap().modified().unwrap();
    // Session 1: a copy inside the store, named like the library row.
    let copy = s.open(&row, &real).unwrap();
    assert!(copy.file.starts_with(s.store.root()));
    assert_eq!(copy.file.file_name().unwrap(), "Game.adf");
    assert_eq!(fs::read(&copy.file).unwrap(), b"disk");
    fs::write(&copy.file, b"disk + save").unwrap();
    // Session 2: the same copy, with the save.
    let again = s.open(&row, &real).unwrap();
    assert_eq!(again, copy);
    assert_eq!(fs::read(&again.file).unwrap(), b"disk + save");
    // The original and the link are as they were; one folder only.
    assert_eq!(fs::read(&real).unwrap(), b"disk");
    assert_eq!(fs::metadata(&real).unwrap().modified().unwrap(), before);
    assert!(fs::symlink_metadata(&row).unwrap().file_type().is_symlink());
    assert_eq!(s.folders().len(), 1);
    assert_eq!(
        s.store
            .existing(&row, &OriginalFile::inspect(&real).unwrap()),
        Some(copy)
    );
}

#[test]
fn a_replaced_original_is_never_silently_used_and_the_player_chooses() {
    let s = scratch();
    let real = s.original("Real.adf", b"disk");
    let row = s.link("Game.adf", &real);
    let copy = s.open(&row, &real).unwrap();
    fs::write(&copy.file, b"disk + save").unwrap();
    // The original is replaced by different content under the same name.
    fs::remove_file(&real).unwrap();
    fs::write(&real, b"another disk, longer").unwrap();
    let Err(CopyRefusal::OriginalChanged { copy: kept, reason }) = s.open(&row, &real) else {
        panic!("a replaced original must be refused with the choice");
    };
    assert_eq!(kept, copy);
    assert!(reason.contains("has not been touched"), "{reason}");
    assert_eq!(fs::read(&copy.file).unwrap(), b"disk + save");
    // Still refused the next time: nothing was decided for the player.
    assert!(matches!(
        s.open(&row, &real),
        Err(CopyRefusal::OriginalChanged { .. })
    ));
    // Choice one: keep playing the saved copy.
    let original = OriginalFile::inspect(&real).unwrap();
    let kept = s.store.keep_saved_copy(&row, &original).unwrap();
    assert_eq!(kept, copy);
    assert_eq!(fs::read(&copy.file).unwrap(), b"disk + save");
    assert_eq!(s.open(&row, &real).unwrap(), copy);
    assert!(journal_of(&copy).contains("kept the saved copy"));
    // Replaced once more; choice two: start again from the new original.
    fs::remove_file(&real).unwrap();
    fs::write(&real, b"a third disk altogether").unwrap();
    assert!(matches!(
        s.open(&row, &real),
        Err(CopyRefusal::OriginalChanged { .. })
    ));
    let original = OriginalFile::inspect(&real).unwrap();
    let (fresh, aside) = s.store.start_again_from_original(&row, &original).unwrap();
    assert_eq!(fs::read(&fresh.file).unwrap(), b"a third disk altogether");
    let aside = aside.expect("the saved copy was moved aside");
    assert_eq!(fs::read(aside.join("Game.adf")).unwrap(), b"disk + save");
    assert!(journal_of(&fresh).contains("moving the saved copy aside"));
    assert_eq!(fs::read(&real).unwrap(), b"a third disk altogether");
}

#[test]
fn an_original_that_was_only_touched_keeps_its_copy() {
    let s = scratch();
    let real = s.original("Real.adf", b"disk");
    let row = s.link("Game.adf", &real);
    let copy = s.open(&row, &real).unwrap();
    fs::write(&copy.file, b"disk + save").unwrap();
    // Same bytes written again: a new time, the same content.
    fs::remove_file(&real).unwrap();
    fs::write(&real, b"disk").unwrap();
    assert_eq!(s.open(&row, &real).unwrap(), copy);
    assert_eq!(fs::read(&copy.file).unwrap(), b"disk + save");
}

#[test]
fn a_renamed_library_row_and_a_moved_original_keep_the_save() {
    let s = scratch();
    let real = s.original("Real.adf", b"disk");
    let row = s.link("Game.adf", &real);
    let copy = s.open(&row, &real).unwrap();
    fs::write(&copy.file, b"disk + save").unwrap();
    // The library row is renamed.
    let renamed = s.root.join("library/Game (Europe).adf");
    fs::rename(&row, &renamed).unwrap();
    let after = s.open(&renamed, &real).unwrap();
    assert_ne!(after.folder, copy.folder);
    assert_eq!(after.file.file_name().unwrap(), "Game (Europe).adf");
    assert_eq!(fs::read(&after.file).unwrap(), b"disk + save");
    assert_eq!(s.folders().len(), 1, "no second copy beside the first");
    assert!(journal_of(&after).contains("adopted"));
    // The original is moved (same file, new path) and the link re-pointed.
    let moved = s.root.join("store/Moved.adf");
    fs::rename(&real, &moved).unwrap();
    fs::remove_file(&renamed).unwrap();
    symlink(&moved, &renamed).unwrap();
    let still = s.open(&renamed, &moved).unwrap();
    assert_eq!(still, after);
    assert_eq!(fs::read(&still.file).unwrap(), b"disk + save");
    assert_eq!(s.folders().len(), 1);
}

#[test]
fn a_different_game_at_the_same_library_path_does_not_inherit_the_save() {
    let s = scratch();
    let first = s.original("First.adf", b"first disk");
    let second = s.original("Second.adf", b"second disk!");
    let row = s.link("Game.adf", &first);
    let copy = s.open(&row, &first).unwrap();
    fs::write(&copy.file, b"first disk + save").unwrap();
    fs::remove_file(&row).unwrap();
    symlink(&second, &row).unwrap();
    // Never handed the first game's saved copy without being asked.
    assert!(matches!(
        s.open(&row, &second),
        Err(CopyRefusal::OriginalChanged { .. })
    ));
    assert_eq!(fs::read(&copy.file).unwrap(), b"first disk + save");
}

#[test]
fn reset_moves_the_copy_aside_and_the_next_start_copies_the_original_again() {
    let s = scratch();
    let real = s.original("Real.adf", b"disk");
    let row = s.link("Game.adf", &real);
    let copy = s.open(&row, &real).unwrap();
    fs::write(&copy.file, b"disk + save").unwrap();
    let aside = copy.reset().unwrap().expect("there was a copy");
    assert!(aside.starts_with(&copy.folder));
    assert_eq!(fs::read(aside.join("Game.adf")).unwrap(), b"disk + save");
    assert_eq!(copy.reset().unwrap(), None);
    let fresh = s.open(&row, &real).unwrap();
    assert_eq!(fresh, copy);
    assert_eq!(fs::read(&fresh.file).unwrap(), b"disk");
    assert_eq!(fs::read(aside.join("Game.adf")).unwrap(), b"disk + save");
    let journal = journal_of(&copy);
    assert!(
        journal.contains("reset: the copy was moved to"),
        "{journal}"
    );
    assert!(journal.contains("copied the original again"), "{journal}");
}

#[test]
fn a_link_or_a_folder_is_never_taken_for_the_original() {
    let s = scratch();
    let real = s.original("Real.adf", b"disk");
    let row = s.link("Game.adf", &real);
    assert!(OriginalFile::inspect(&row).is_err());
    assert!(OriginalFile::inspect(&s.root.join("store")).is_err());
    assert!(OriginalFile::inspect(&s.root.join("store/gone.adf")).is_err());
    assert!(!s.store.root().exists(), "inspecting creates nothing");
}
