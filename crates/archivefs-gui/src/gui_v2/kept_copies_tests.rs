use super::*;
use archivefs_core::memory_card_inventory::restore_guard::CardWriteLease;
use archivefs_core::save_snapshots::tree_restore::safety::DirectorySaveBinding;
use std::fs;

struct NoEmulator;
impl QuiescenceProvider for NoEmulator {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Unknown
    }
    fn observe_under_card_lease(
        &self,
        _: &DirectorySaveBinding,
        _: &CardWriteLease,
    ) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
}

#[test]
fn the_page_steps_back_up_restore_and_undo_one_games_copy() {
    let dir = tempfile::tempdir().unwrap();
    let folders = Folders {
        copies: dir.path().join("game-working"),
        snapshots: dir.path().join("snapshots"),
        journals: dir.path().join("journals"),
        status: dir.path().join("status"),
        destination: None,
        automatic: true,
        keep: 3,
    };
    let game = dir.path().join("Game.crt");
    let folder = folders.copies.join("0123456789abcdef01234567");
    fs::create_dir_all(&folder).unwrap();
    let copy = folder.join("Game.crt");
    fs::write(&copy, b"good progress").unwrap();
    fs::write(
        folder.join("emuwiz-played-from-0123456789abcdef.json"),
        serde_json::to_vec(&game).unwrap(),
    )
    .unwrap();
    let step = |step| {
        run_with(
            &folders,
            Job {
                game: game.clone(),
                step,
            },
            &NoEmulator,
        )
    };
    let looked = step(Step::Look);
    assert!(looked.result.is_none());
    assert_eq!(looked.copies[0].folder, folder);

    let made = step(Step::BackUp(folder.clone()));
    assert!(made.result.unwrap().unwrap().contains("Backed up"));
    fs::write(&copy, b"later progress").unwrap();
    let backup = made.copies[0].backups[0].snapshot.clone();
    let previewed = step(Step::Preview(Box::new(backup)));
    assert_eq!(fs::read(&copy).unwrap(), b"later progress");
    let confirm = previewed.confirm.unwrap();
    assert_eq!(
        confirm.preview.files_to_replace,
        [
            PathBuf::from("Game.crt"),
            PathBuf::from("emuwiz-played-from-0123456789abcdef.json"),
        ]
    );

    let restored = step(Step::Restore(confirm.clone()));
    restored.result.unwrap().unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"good progress");
    // The same confirmation is not good for a second time.
    fs::write(&copy, b"played since").unwrap();
    assert!(step(Step::Restore(confirm)).result.unwrap().is_err());
    let journal = restored.copies[0].journal.clone().unwrap();
    assert!(
        step(Step::Undo(Box::new(journal.clone())))
            .result
            .unwrap()
            .is_err()
    );
    assert_eq!(fs::read(&copy).unwrap(), b"played since");
    fs::write(&copy, b"good progress").unwrap();
    step(Step::Undo(Box::new(journal))).result.unwrap().unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"later progress");
}
