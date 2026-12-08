use super::*;
use crate::launch::dosbox_overlay::{OverlayStore, RealFolder, SetAsideReason};
use std::fs;

struct World {
    _dir: tempfile::TempDir,
    real: RealFolder,
    overlay: GameOverlay,
}

/// A game folder in `store/` (the original), linked into the library, and
/// the game's folder of kept changes in an empty EmuWiz data folder.
fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let folder = root.join("store/Keen");
    fs::create_dir_all(folder.join("DATA/LEVELS")).unwrap();
    fs::write(folder.join("dosbox.conf"), "[autoexec]\nKEEN.EXE\n").unwrap();
    fs::write(folder.join("KEEN.EXE"), [0x4d; 2000]).unwrap();
    fs::write(folder.join("DATA/LEVELS/L1.DAT"), [0x31; 700]).unwrap();
    fs::create_dir(folder.join("EMPTY")).unwrap();
    fs::create_dir_all(root.join("library")).unwrap();
    let row = root.join("library/Commander Keen");
    std::os::unix::fs::symlink(&folder, &row).unwrap();
    let real = RealFolder::inspect(&folder).unwrap();
    let overlay = OverlayStore::at(root.join("data/dos-overlays"))
        .open(&row, &real, "config-sha")
        .unwrap();
    World {
        _dir: dir,
        real,
        overlay,
    }
}

/// Every file under `folder` by its path inside it, with its bytes.
fn everything(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(root: &Path, dir: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                found.push((
                    entry.path().strip_prefix(root).unwrap().to_path_buf(),
                    Vec::new(),
                ));
                walk(root, &entry.path(), found);
            } else {
                found.push((
                    entry.path().strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(entry.path()).unwrap(),
                ));
            }
        }
    }
    let mut found = Vec::new();
    walk(folder, folder, &mut found);
    found.sort();
    found
}

fn never() -> AtomicBool {
    AtomicBool::new(false)
}

#[test]
fn the_player_is_told_the_size_and_the_place_before_anything_is_copied() {
    let w = world();
    let offer = offer(&w.overlay, &never()).unwrap();
    assert_eq!(
        offer.size,
        FolderSize {
            files: 3,
            bytes: 2000 + 700 + 20,
        }
    );
    assert_eq!(offer.destination, w.overlay.folder.join("copy"));
    let sentence = offer.sentence();
    assert!(
        sentence.starts_with(
            "On this computer EmuWiz cannot keep your changes separate from a linked folder, so \
             it needs its own copy of this game to play it (2.7 KB, in "
        ),
        "{sentence}"
    );
    assert!(sentence.contains(&offer.destination.display().to_string()));
    // Asking wrote nothing.
    assert!(!offer.destination.exists());
    assert_eq!(kept_copy(&w.overlay), None);
}

#[test]
fn sizes_are_said_in_words() {
    assert_eq!(size_words(999), "999 bytes");
    assert_eq!(size_words(2_720), "2.7 KB");
    assert_eq!(size_words(340_000_000), "340.0 MB");
    assert_eq!(size_words(1_200_000_000), "1.2 GB");
}

#[test]
fn a_copy_that_does_not_fit_is_refused_in_plain_words() {
    let offer = CopyOffer {
        size: FolderSize {
            files: 10,
            bytes: 1_200_000_000,
        },
        destination: PathBuf::from("/data/dos-overlays/k/copy"),
        free_bytes: 1_500_000_000,
    };
    let refusal = offer.space_refusal().expect("too little space");
    // 1.2 GB for the game and 1 GB that must stay free after it.
    assert_eq!(
        refusal,
        "Not enough free space in /data/dos-overlays/k/copy: the copy needs 1.2 GB and EmuWiz keeps \
         1 GB free, so 2.2 GB is needed. 1.5 GB is free."
    );
    let roomy = CopyOffer {
        free_bytes: 1_200_000_000 + FREE_SPACE_RESERVE,
        ..offer
    };
    assert_eq!(roomy.space_refusal(), None);
}

#[test]
fn the_copy_is_the_whole_game_folder_and_the_original_is_only_read() {
    let w = world();
    let before = everything(&w.real.path);
    let modified = fs::metadata(w.real.path.join("KEEN.EXE"))
        .unwrap()
        .modified()
        .unwrap();
    let told = std::cell::Cell::new((0, 0));

    let copy = keep_copy(
        &w.overlay,
        &|copied, total| told.set((copied, total)),
        &never(),
    )
    .unwrap();

    assert_eq!(copy, w.overlay.folder.join("copy"));
    assert_eq!(everything(&copy), before);
    assert_eq!(told.get(), (2720, 2720));
    assert_eq!(everything(&w.real.path), before);
    assert_eq!(
        fs::metadata(w.real.path.join("KEEN.EXE"))
            .unwrap()
            .modified()
            .unwrap(),
        modified
    );
    // The game is on its copy from now on, and says so.
    assert_eq!(w.overlay.mechanism().as_deref(), Some(WORD));
    assert_eq!(kept_copy(&w.overlay), Some(copy));
    // A second copy is never made over it.
    assert!(keep_copy(&w.overlay, &|_, _| {}, &never()).is_err());
}

#[test]
fn a_read_only_file_in_the_original_is_writable_in_the_kept_copy() {
    use std::os::unix::fs::PermissionsExt;
    let w = world();
    let original = w.real.path.join("KEEN.EXE");
    fs::set_permissions(&original, fs::Permissions::from_mode(0o444)).unwrap();

    let copy = keep_copy(&w.overlay, &|_, _| {}, &never()).unwrap();

    // The game must be able to update its own file in the copy...
    let mode = fs::metadata(copy.join("KEEN.EXE"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(mode & 0o200, 0, "owner-write is missing: {mode:o}");
    fs::write(copy.join("KEEN.EXE"), b"updated by the game").unwrap();
    // ...and the original keeps its own mode and bytes.
    assert_eq!(
        fs::metadata(&original).unwrap().permissions().mode() & 0o777,
        0o444
    );
    assert_ne!(fs::read(&original).unwrap(), b"updated by the game");
}

#[test]
fn a_cancelled_copy_keeps_nothing_and_is_not_played() {
    let w = world();
    let cancel = AtomicBool::new(false);
    // Cancelled after the first file.
    let refused = keep_copy(
        &w.overlay,
        &|_, _| cancel.store(true, Ordering::Relaxed),
        &cancel,
    )
    .unwrap_err();
    assert!(refused.contains("cancelled"), "{refused}");
    assert_eq!(kept_copy(&w.overlay), None);
    let left: Vec<String> = fs::read_dir(&w.overlay.folder)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("copy"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    // It can be made afterwards.
    keep_copy(&w.overlay, &|_, _| {}, &never()).unwrap();
}

#[test]
fn a_game_whose_saves_are_in_a_layer_is_never_moved_to_a_copy() {
    let w = world();
    fs::write(w.overlay.mount.upper.join("SAVE.DAT"), "level 3").unwrap();
    let refused = keep_copy(&w.overlay, &|_, _| {}, &never()).unwrap_err();
    assert!(refused.contains("nothing was changed"), "{refused}");
    assert!(offer(&w.overlay, &never()).is_err());
    assert_eq!(kept_copy(&w.overlay), None);
    assert_eq!(
        fs::read_to_string(w.overlay.mount.upper.join("SAVE.DAT")).unwrap(),
        "level 3"
    );
}

#[test]
fn a_folder_with_a_link_inside_is_not_copied() {
    let w = world();
    std::os::unix::fs::symlink("/etc/hostname", w.real.path.join("LINK")).unwrap();
    let refused = keep_copy(&w.overlay, &|_, _| {}, &never()).unwrap_err();
    assert!(refused.contains("neither a file nor a folder"), "{refused}");
    assert_eq!(kept_copy(&w.overlay), None);
}

#[test]
fn a_save_in_the_copy_is_there_next_time_and_reset_keeps_it_and_brings_it_back() {
    let w = world();
    let before = everything(&w.real.path);
    let copy = keep_copy(&w.overlay, &|_, _| {}, &never()).unwrap();
    // The game saves into its folder; the next start finds the same copy.
    fs::write(copy.join("SAVE.DAT"), "level 3").unwrap();
    assert_eq!(kept_copy(&w.overlay), Some(copy.clone()));
    assert_eq!(
        fs::read_to_string(copy.join("SAVE.DAT")).unwrap(),
        "level 3"
    );
    assert_eq!(everything(&w.real.path), before);

    // Reset: the copy is moved aside whole, not deleted.
    let aside = w.overlay.reset().unwrap().expect("something to set aside");
    assert_eq!(kept_copy(&w.overlay), None);
    assert_eq!(
        fs::read_to_string(aside.join("SAVE.DAT")).unwrap(),
        "level 3"
    );
    let earlier = w.overlay.earlier();
    assert_eq!(earlier.len(), 1);
    assert_eq!(earlier[0].path, aside);
    assert_eq!(earlier[0].reason, SetAsideReason::Reset);
    w.overlay.set_kept_by_player(&aside, true).unwrap();
    assert!(w.overlay.earlier()[0].kept_by_player);

    // Started again from the original, then the earlier copy is used again.
    let fresh = keep_copy(&w.overlay, &|_, _| {}, &never()).unwrap();
    fs::write(fresh.join("SAVE.DAT"), "level 1").unwrap();
    let replaced = w
        .overlay
        .use_again(&aside)
        .unwrap()
        .expect("the current copy is kept too");
    assert_eq!(
        fs::read_to_string(copy.join("SAVE.DAT")).unwrap(),
        "level 3"
    );
    assert_eq!(
        fs::read_to_string(replaced.join("SAVE.DAT")).unwrap(),
        "level 1"
    );
    assert_eq!(kept_copy(&w.overlay), Some(copy));
    assert_eq!(everything(&w.real.path), before);
}

#[test]
fn a_copy_whose_reviewed_file_changed_is_not_started() {
    let w = world();
    let copy = keep_copy(&w.overlay, &|_, _| {}, &never()).unwrap();
    let conf = w.real.path.join("dosbox.conf");
    let exe = w.real.path.join("KEEN.EXE");
    assert_eq!(
        copy_replaces_reviewed_file(&copy, &w.real.path, &[&conf, &exe]),
        None
    );
    // A save beside them changes nothing.
    fs::write(copy.join("SAVE.DAT"), "level 3").unwrap();
    assert_eq!(
        copy_replaces_reviewed_file(&copy, &w.real.path, &[&conf, &exe]),
        None
    );
    fs::write(copy.join("dosbox.conf"), "[autoexec]\nOTHER.EXE\n").unwrap();
    let refusal = copy_replaces_reviewed_file(&copy, &w.real.path, &[&conf, &exe]).unwrap();
    assert!(refusal.contains("dosbox.conf"), "{refusal}");
    assert!(refusal.contains("Reset this game's changes"), "{refusal}");
}
