//! Whole-card restore. Every card, backup and journal is a synthetic file in
//! a temporary folder.

use super::backup::{CardBackup, backup_card, list_backups};
use super::restore::{Places, RestorePreview, preview, recover, restore_with, undo_with};
use super::tests::{add_ecc, ps1_card, ps1_save};
use super::*;
use crate::memory_card_inventory::restore_guard::{Ps2RecoveryOutcome, load_ps2_restore_journal};
use crate::memory_card_inventory::tests::ps2_inventory_fixture;
use crate::save_library::storage::{Guard, Mounts};
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};

/// Answers for one emulator; every other one is closed.
struct Only(&'static str, EmulatorQuiescence);
impl QuiescenceProvider for Only {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        if binding.emulator == self.0 {
            self.1
        } else {
            EmulatorQuiescence::Closed
        }
    }
}
const CLOSED: Only = Only("none", EmulatorQuiescence::Closed);

struct World {
    dir: tempfile::TempDir,
    card: PathBuf,
    places: Places,
    backup: CardBackup,
    before: Vec<u8>,
    after: Vec<u8>,
}

impl World {
    /// `before` is backed up, then the card is played on and becomes `after`.
    fn new(before: Vec<u8>, after: Vec<u8>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let places = Places {
            backups: dir.path().join("data/memory-card-backups"),
            journals: dir.path().join("data/card-change-journals"),
        };
        let cards = dir.path().join("cards");
        fs::create_dir(&cards).unwrap();
        let card = cards.join("card.mcd");
        fs::write(&card, &before).unwrap();
        let backup = backup_card(&card, &places.backups).unwrap();
        fs::write(&card, &after).unwrap();
        Self {
            dir,
            card,
            places,
            backup,
            before,
            after,
        }
    }

    fn ps1() -> Self {
        Self::new(
            ps1_card(&[ps1_save("BASLUS-00594GAME", 1, "Crash 2 Save")]),
            ps1_card(&[ps1_save("BESCES-01237DATA", 2, "Tomb File")]),
        )
    }

    fn preview(&self) -> Result<RestorePreview, CardError> {
        preview(&self.backup.record_file(), None, &Guard::default())
    }

    fn restore(&self, preview: &RestorePreview) -> Result<super::restore::Restored, CardError> {
        restore_with(preview, &self.places, &Guard::default(), &CLOSED)
    }

    fn now(&self) -> Vec<u8> {
        fs::read(&self.card).unwrap()
    }

    /// Nothing but the card is left in its folder.
    fn tidy(&self) {
        let names: Vec<_> = fs::read_dir(self.card.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["card.mcd"]);
    }
}

fn refused(result: Result<impl std::fmt::Debug, CardError>, words: &str) {
    let text = result.expect_err("refused").to_string();
    assert!(text.contains(words), "{text}");
}

#[test]
fn a_whole_card_comes_back_and_undo_returns_the_other_byte_for_byte() {
    let data = ps2_inventory_fixture();
    let mut played = data.clone();
    // A byte of a save's own content, past every structure.
    let last = played.len() - 1;
    played[last] ^= 0x55;
    for (before, after) in [
        (
            ps1_card(&[ps1_save("BASLUS-00594GAME", 1, "Crash 2 Save")]),
            ps1_card(&[ps1_save("BESCES-01237DATA", 2, "Tomb File")]),
        ),
        (data.clone(), played.clone()),
        // With ECC, the way PCSX2 writes its cards.
        (add_ecc(&data), add_ecc(&played)),
    ] {
        let world = World::new(before, after);
        let preview = world.preview().unwrap();
        let done = world.restore(&preview).unwrap();
        assert_eq!(world.now(), world.before);
        assert_eq!(fs::read(&done.previous).unwrap(), world.after);
        assert_eq!(done.notice, None);
        world.tidy();
        // The previous card is itself a backup that can be restored.
        assert_eq!(list_backups(&world.places.backups).len(), 2);
        assert_eq!(super::restore::changes(&world.places).records.len(), 1);

        undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
        assert_eq!(world.now(), world.after);
        world.tidy();
        refused(
            undo_with(&done.journal, &Guard::default(), &CLOSED),
            "already undone",
        );
    }
}

#[test]
fn the_preview_names_what_comes_back_and_what_goes() {
    let world = World::ps1();
    let preview = world.preview().unwrap();
    assert_eq!(preview.saves_after, ["BASLUS-00594GAME"]);
    assert_eq!(preview.saves_lost, ["BESCES-01237DATA"]);
    assert!(!preview.card_unreadable);
    assert_eq!(world.now(), world.after);
    assert!(!world.places.journals.exists());
}

#[test]
fn every_emulator_that_may_hold_a_card_refuses_restore_and_undo() {
    let world = World::ps1();
    let preview = world.preview().unwrap();
    for emulator in [
        "pcsx2",
        "duckstation",
        "retroarch",
        "rpcs3",
        "other playstation",
    ] {
        for state in [
            EmulatorQuiescence::Running,
            EmulatorQuiescence::CardInUse,
            EmulatorQuiescence::Unknown,
        ] {
            let seen = Only(emulator, state);
            let result = restore_with(&preview, &world.places, &Guard::default(), &seen);
            assert!(result.is_err(), "{emulator} {state:?}");
            assert_eq!(world.now(), world.after);
        }
    }
    refused(
        restore_with(
            &preview,
            &world.places,
            &Guard::default(),
            &Only("duckstation", EmulatorQuiescence::Running),
        ),
        "DuckStation is running",
    );
    world.tidy();
    let done = world.restore(&preview).unwrap();
    refused(
        undo_with(
            &done.journal,
            &Guard::default(),
            &Only("retroarch", EmulatorQuiescence::Running),
        ),
        "RetroArch is running",
    );
    assert_eq!(world.now(), world.before);
}

#[test]
fn a_card_open_for_writing_is_refused() {
    let world = World::ps1();
    let preview = world.preview().unwrap();
    let open = fs::OpenOptions::new()
        .write(true)
        .open(&world.card)
        .unwrap();
    assert!(world.restore(&preview).is_err());
    assert_eq!(world.now(), world.after);
    drop(open);
    world.restore(&preview).unwrap();
}

#[test]
fn a_card_changed_after_the_preview_or_after_the_restore_is_kept() {
    let world = World::ps1();
    let preview = world.preview().unwrap();
    let third = ps1_card(&[ps1_save("BASLUS-00001MORE", 1, "Played on")]);
    fs::write(&world.card, &third).unwrap();
    refused(world.restore(&preview), "changed after it was shown");
    assert_eq!(world.now(), third);
    world.tidy();

    let done = world.restore(&world.preview().unwrap()).unwrap();
    let fourth = ps1_card(&[ps1_save("BASLUS-00002MORE", 1, "Played again")]);
    fs::write(&world.card, &fourth).unwrap();
    refused(
        undo_with(&done.journal, &Guard::default(), &CLOSED),
        "Undo is not possible",
    );
    assert_eq!(world.now(), fourth);
}

#[test]
fn a_damaged_or_replaced_backup_is_never_restored() {
    let world = World::ps1();
    let shown = world.preview().unwrap();
    let mut damaged = world.before.clone();
    damaged[20_000] ^= 1;
    fs::write(&world.backup.backup_file, &damaged).unwrap();
    refused(world.preview(), "no longer matches its record");
    refused(world.restore(&shown), "backup changed");
    fs::remove_file(&world.backup.backup_file).unwrap();
    std::os::unix::fs::symlink(&world.card, &world.backup.backup_file).unwrap();
    assert!(world.preview().is_err());
    assert!(world.restore(&shown).is_err());
    assert_eq!(world.now(), world.after);
    world.tidy();
}

#[test]
fn only_a_card_of_the_same_kind_and_size_is_replaced() {
    let world = World::ps1();
    let record = world.backup.record_file();
    let other = world.dir.path().join("other.ps2");
    fs::write(&other, ps2_inventory_fixture()).unwrap();
    refused(
        preview(&record, Some(&other), &Guard::default()),
        "the backup is a PS1 card",
    );
    // A file of the right size that is no card: only at the backup's own place.
    let file = vec![7u8; world.before.len()];
    fs::write(&other, &file).unwrap();
    refused(
        preview(&record, Some(&other), &Guard::default()),
        "Not a PlayStation memory card",
    );
    fs::write(&world.card, &file).unwrap();
    let shown = world.preview().unwrap();
    assert!(shown.card_unreadable);
    let done = world.restore(&shown).unwrap();
    assert_eq!(world.now(), world.before);
    assert_eq!(fs::read(&done.previous).unwrap(), file);
    undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
    assert_eq!(world.now(), file);

    fs::write(&world.card, &file[..100]).unwrap();
    refused(world.preview(), "same size");
}

#[test]
fn a_linked_card_is_refused() {
    let world = World::ps1();
    let real = world.dir.path().join("real.mcd");
    fs::rename(&world.card, &real).unwrap();
    std::os::unix::fs::symlink(&real, &world.card).unwrap();
    assert!(world.preview().is_err());
    assert_eq!(fs::read(&real).unwrap(), world.after);
}

#[test]
fn other_storage_is_not_read_or_written() {
    let world = World::ps1();
    let shown = world.preview().unwrap();
    let away = Guard {
        fixed: Some(Mounts::default()),
    };
    assert!(preview(&world.backup.record_file(), None, &away).is_err());
    assert!(restore_with(&shown, &world.places, &away, &CLOSED).is_err());
    let done = world.restore(&shown).unwrap();
    assert!(undo_with(&done.journal, &away, &CLOSED).is_err());
    assert!(recover(&done.journal, &away).is_err());
    assert_eq!(world.now(), world.before);
}

#[test]
fn the_same_content_is_not_written_again() {
    let world = World::ps1();
    fs::write(&world.card, &world.before).unwrap();
    refused(
        world.restore(&world.preview().unwrap()),
        "already has exactly this content",
    );
}

#[test]
fn recovery_leaves_a_finished_restore_alone() {
    let world = World::ps1();
    let done = world.restore(&world.preview().unwrap()).unwrap();
    assert!(matches!(
        recover(&done.journal, &Guard::default()).unwrap(),
        Ps2RecoveryOutcome::NothingToDo(_)
    ));
    let journal = load_ps2_restore_journal(&done.journal).unwrap();
    assert_eq!(journal.psu_path, world.backup.backup_file);
    assert_eq!(world.now(), world.before);
}
