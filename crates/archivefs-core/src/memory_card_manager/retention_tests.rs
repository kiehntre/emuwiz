//! Synthetic cards in a temporary folder only.

use super::*;
use crate::memory_card_inventory::tests::ps2_inventory_fixture;
use crate::memory_card_manager::backup::{backup_card, backup_card_reusing};
use crate::save_library::storage::Guard;
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};
use std::fs;

struct Free(u64);
impl RestoreSpaceProvider for Free {
    fn available_bytes(&self, _: &Path) -> std::io::Result<u64> {
        Ok(self.0)
    }
}
const PLENTY: Free = Free(u64::MAX);

struct Closed;
impl QuiescenceProvider for Closed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
}

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    places: Places,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let places = Places {
            backups: root.join("backups"),
            journals: root.join("journals"),
        };
        fs::create_dir_all(root.join("cards")).unwrap();
        Self {
            _dir: dir,
            root,
            places,
        }
    }

    /// A card file `name` whose content differs by `turn`.
    fn card(&self, name: &str, turn: u8) -> PathBuf {
        let mut bytes = ps2_inventory_fixture();
        bytes[(41 + 3) * 1024] = turn;
        let path = self.root.join("cards").join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    /// An automatic backup of `card`, recorded as made at `when`.
    fn automatic(&self, card: &Path, when: u64) -> CardBackup {
        let (mut backup, made) =
            backup_card_reusing(card, &self.places.backups, BackupKind::Automatic, &PLENTY)
                .unwrap();
        assert!(made);
        backup.created_unix_seconds = when;
        fs::write(backup.record_file(), serde_json::to_vec(&backup).unwrap()).unwrap();
        backup
    }

    fn files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = list_backups(&self.places.backups)
            .into_iter()
            .map(|b| b.backup_file)
            .collect();
        files.sort();
        files
    }
}

#[test]
fn the_newest_three_automatic_backups_of_each_card_stay_and_nothing_else_is_removed() {
    let world = World::new();
    let mut automatic = Vec::new();
    for turn in 0..5u8 {
        let card = world.card("Mcd001.ps2", turn);
        automatic.push(world.automatic(&card, 1_000 + u64::from(turn)));
    }
    // Made by the person: never removed by EmuWiz, and not counted.
    let card = world.card("Mcd001.ps2", 50);
    let manual = backup_card(&card, &world.places.backups).unwrap();
    // A recovery copy still waited on, and another card's backup.
    let card = world.card("Mcd001.ps2", 60);
    let (waiting, _) = backup_card_reusing(
        &card,
        &world.places.backups,
        BackupKind::RecoveryCopy,
        &PLENTY,
    )
    .unwrap();
    let other = world.card("Mcd002.ps2", 70);
    let other = world.automatic(&other, 900);
    let recoveries = [(
        waiting.record_file(),
        Hold::Recovery(world.root.join("records/1.json")),
    )];

    let uses = survey(&world.places, &recoveries);
    let before = total_bytes(&uses);
    let removed = prune(&world.places.backups, &uses, 3);
    let gone: Vec<PathBuf> = removed.iter().map(|(file, _)| file.clone()).collect();
    assert_eq!(gone.len(), 2);
    assert!(gone.contains(&automatic[0].backup_file) && gone.contains(&automatic[1].backup_file));
    let left = world.files();
    for kept in [
        &automatic[2],
        &automatic[3],
        &automatic[4],
        &manual,
        &waiting,
        &other,
    ] {
        assert!(left.contains(&kept.backup_file), "{kept:?}");
    }
    let freed: u64 = removed.iter().map(|(_, bytes)| bytes).sum();
    assert_eq!(
        total_bytes(&survey(&world.places, &recoveries)),
        before - freed
    );
}

#[test]
fn a_held_backup_is_never_deleted_and_a_free_one_is_on_request() {
    let world = World::new();
    let card = world.card("Mcd001.ps2", 1);
    let backup = world.automatic(&card, 1_000);
    let recoveries = [(
        backup.record_file(),
        Hold::Recovery(world.root.join("records/1.json")),
    )];
    let held = survey(&world.places, &recoveries).pop().unwrap();
    assert!(!held.deletable());
    assert!(
        delete(&world.places.backups, &held)
            .unwrap_err()
            .contains("recovery")
    );
    assert!(backup.backup_file.exists());

    let free = survey(&world.places, &[]).pop().unwrap();
    assert_eq!(
        delete(&world.places.backups, &free).unwrap(),
        backup.size_bytes
    );
    assert!(!backup.backup_file.exists() && !backup.record_file().exists());
    assert!(world.files().is_empty());
}

#[test]
fn an_identical_backup_is_reused_and_a_full_disk_refuses_a_new_one() {
    let world = World::new();
    let card = world.card("Mcd001.ps2", 1);
    let first = world.automatic(&card, 1_000);
    let (again, made) =
        backup_card_reusing(&card, &world.places.backups, BackupKind::Automatic, &PLENTY).unwrap();
    assert!(!made);
    assert_eq!(again.backup_file, first.backup_file);
    assert_eq!(world.files().len(), 1);

    let changed = world.card("Mcd001.ps2", 2);
    let error = backup_card_reusing(
        &changed,
        &world.places.backups,
        BackupKind::Automatic,
        &Free(1024),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("not enough free space"),
        "{error}"
    );
    assert_eq!(world.files().len(), 1);
}

#[test]
fn the_backup_an_undo_needs_stays_until_the_card_moves_on() {
    let world = World::new();
    let card = world.card("Mcd001.ps2", 1);
    let target = world.card("Mcd001-new.ps2", 2);
    let (backup, _) = backup_card_reusing(
        &target,
        &world.places.backups,
        BackupKind::Automatic,
        &PLENTY,
    )
    .unwrap();
    let guard = Guard::default();
    let preview = restore::preview(&backup.record_file(), Some(&card), &guard).unwrap();
    let done = restore::restore_with(&preview, &world.places, &guard, &Closed).unwrap();
    let previous = done.previous.unwrap();

    let uses = survey(&world.places, &[]);
    let kept = uses
        .iter()
        .find(|u| u.backup.backup_file == previous)
        .unwrap();
    assert_eq!(kept.backup.kind, BackupKind::Automatic);
    assert_eq!(kept.holds, [Hold::Undo(done.journal.clone())]);
    // Even keeping none, what Undo needs stays.
    prune(&world.places.backups, &uses, 0);
    assert!(previous.exists());
    restore::undo_with(&done.journal, &guard, &Closed).unwrap();

    // Restored again, then the card is played on: Undo can no longer use it.
    let preview = restore::preview(&backup.record_file(), Some(&card), &guard).unwrap();
    let done = restore::restore_with(&preview, &world.places, &guard, &Closed).unwrap();
    let previous = done.previous.unwrap();
    let mut played = fs::read(&card).unwrap();
    played[(41 + 3) * 1024 + 1] ^= 0xff;
    fs::write(&card, played).unwrap();
    let uses = survey(&world.places, &[]);
    let free = uses
        .iter()
        .find(|u| u.backup.backup_file == previous)
        .unwrap();
    assert!(free.holds.is_empty() && free.automatic_and_free());
}

#[test]
fn a_backup_the_card_was_restored_from_stays_and_an_unfinished_or_unreadable_change_holds_what_it_may_need()
 {
    let world = World::new();
    let card = world.card("Mcd001.ps2", 1);
    let target = world.card("Mcd001-new.ps2", 2);
    let other = world.automatic(&world.card("Mcd002.ps2", 3), 10);
    let (backup, _) = backup_card_reusing(
        &target,
        &world.places.backups,
        BackupKind::Automatic,
        &PLENTY,
    )
    .unwrap();
    let guard = Guard::default();
    let preview = restore::preview(&backup.record_file(), Some(&card), &guard).unwrap();
    let done = restore::restore_with(&preview, &world.places, &guard, &Closed).unwrap();
    let previous = done.previous.unwrap();
    let holds_of = |file: &Path| {
        survey(&world.places, &[])
            .into_iter()
            .find(|u| u.backup.backup_file == file)
            .unwrap()
            .holds
    };

    // Restored from: it stays, whatever the retention.
    assert_eq!(
        holds_of(&backup.backup_file),
        [Hold::RestoredFrom(done.journal.clone())]
    );
    assert!(holds_of(&other.backup_file).is_empty());
    prune(&world.places.backups, &survey(&world.places, &[]), 0);
    assert!(backup.backup_file.exists());

    // The same change, not finished: both backups it names are held.
    let finished = fs::read_to_string(&done.journal).unwrap();
    assert!(finished.contains("\"Published\""), "{finished}");
    fs::write(
        &done.journal,
        finished.replacen("\"Published\"", "\"Publishing\"", 1),
    )
    .unwrap();
    let unfinished = Hold::Unfinished(done.journal.clone());
    assert!(holds_of(&previous).contains(&unfinished));
    assert!(holds_of(&backup.backup_file).contains(&unfinished));
    assert!(holds_of(&other.backup_file).is_empty());

    // A journal that says nothing readable holds every backup.
    fs::write(&done.journal, "not a journal").unwrap();
    for file in [&previous, &backup.backup_file, &other.backup_file] {
        assert_eq!(
            holds_of(file),
            std::slice::from_ref(&unfinished),
            "{}",
            file.display()
        );
    }
    let uses = survey(&world.places, &[]);
    assert!(prune(&world.places.backups, &uses, 0).is_empty());
    assert!(delete(&world.places.backups, &uses[0]).is_err());
}
