//! Every card here is a disposable synthetic file in a temporary folder.
//! Cards carry error-correction bytes, as PCSX2's own `.ps2` cards do.

use super::*;
use crate::memory_card_inventory::tests::ps2_inventory_fixture;
use crate::memory_card_manager::backup::list_backups;
use crate::memory_card_manager::tests::{add_ecc, psu};
use crate::save_snapshots::tree_restore::safety::{DirectorySaveBinding, EmulatorQuiescence};
use std::fs;

const SERIAL: &str = "SCUS-97472";
/// Another game's save, on the player's card before the session.
const OTHER: &str = "BASLUS-00001TEST";
const THIS_GAME: &str = "BASCUS-97472SOTC";
/// This game's save under a code that is not the disc's.
const ODD: &str = "BASLUS-21000CLSS";
/// Another game, saved on the player's real card after the session began.
const NEWER: &str = "BESLES-55555NEWR";

struct Fixed(EmulatorQuiescence);
impl QuiescenceProvider for Fixed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
}
const CLOSED: Fixed = Fixed(EmulatorQuiescence::Closed);

struct Space(u64);
impl crate::save_snapshots::tree_restore::safety::RestoreSpaceProvider for Space {
    fn available_bytes(&self, _: &Path) -> std::io::Result<u64> {
        Ok(self.0)
    }
}
const PLENTY: Space = Space(u64::MAX);

struct Rig {
    _dir: tempfile::TempDir,
    root: PathBuf,
    progress: Progress,
    guard: Guard,
    built: std::cell::Cell<usize>,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for leaf in [
            "players", "session", "work", "backups", "journals", "records", "build",
        ] {
            fs::create_dir(root.join(leaf)).unwrap();
        }
        fs::write(
            root.join("players/Mcd001.ps2"),
            add_ecc(&ps2_inventory_fixture()),
        )
        .unwrap();
        Rig {
            progress: Progress {
                session_file: root.join("session/Mcd001.ps2"),
                original: root.join("players/Mcd001.ps2"),
                label: "Memory card 1".into(),
                left_by_itself: true,
            },
            root,
            _dir: dir,
            guard: Guard::default(),
            built: Default::default(),
        }
    }

    /// A copy of `card` with these saves added (or replaced), as a game
    /// would write them.
    fn with(&self, card: &Path, saves: &[(&str, u8)]) -> PathBuf {
        let mut current = card.to_path_buf();
        for (name, fill) in saves {
            let n = self.built.get();
            self.built.set(n + 1);
            let save = self.root.join(format!("build/{n}.psu"));
            fs::write(&save, psu(name, "Shadow of the Colossus", &[*fill; 3000])).unwrap();
            let next = self.root.join(format!("build/{n}.ps2"));
            import_save_into_copy_replacing(&current, &save, &next).unwrap();
            current = next;
        }
        current
    }

    /// The session's card: the player's card with these saves written.
    fn session(&self, saves: &[(&str, u8)]) {
        let card = self.with(&self.progress.original, saves);
        fs::copy(card, &self.progress.session_file).unwrap();
    }

    /// The player writes these saves on their real card.
    fn player_saves(&self, saves: &[(&str, u8)]) {
        let card = self.with(&self.progress.original, saves);
        fs::copy(card, &self.progress.original).unwrap();
    }

    fn keeping<'a>(&'a self, quiescence: &'a dyn QuiescenceProvider, when: u64) -> Keeping<'a> {
        Keeping {
            serial: SERIAL.into(),
            work: self.root.join("work"),
            card_backups: self.root.join("backups"),
            journals: self.root.join("journals"),
            records: self.root.join("records"),
            guard: &self.guard,
            quiescence,
            space: &PLENTY,
            keep_automatic: 3,
            unix_seconds: when,
        }
    }

    fn players(&self) -> Vec<u8> {
        fs::read(&self.progress.original).unwrap()
    }

    fn saves(&self) -> BTreeMap<String, String> {
        read_card_with_fingerprints(&self.progress.original)
            .unwrap()
            .1
    }

    fn session_saves(&self) -> BTreeMap<String, String> {
        read_card_with_fingerprints(&self.progress.session_file)
            .unwrap()
            .1
    }

    fn record(&self) -> PathBuf {
        let mut records: Vec<_> = fs::read_dir(self.root.join("records"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file())
            .collect();
        assert_eq!(records.len(), 1, "{records:?}");
        records.pop().unwrap()
    }

    fn baseline(&self) -> Baseline {
        Baseline::of(&self.progress.original).unwrap()
    }
}

#[test]
fn this_games_new_save_is_merged_at_close_and_can_be_undone() {
    let rig = Rig::new();
    let before = rig.players();
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1)]);
    let said = keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    assert!(said.contains(&format!("Kept {THIS_GAME}")));
    let saves = rig.saves();
    assert_eq!(saves.get(THIS_GAME), rig.session_saves().get(THIS_GAME));
    assert_eq!(saves.get(OTHER), baseline.saves.get(OTHER));
    let journal = said
        .split("Undo uses ")
        .nth(1)
        .unwrap()
        .trim_end_matches(").");
    restore::undo_with(Path::new(journal), &rig.guard, &CLOSED).unwrap();
    assert_eq!(rig.players(), before);
}

#[test]
fn a_changed_save_of_this_game_replaces_the_older_copy_and_nothing_else() {
    let rig = Rig::new();
    rig.player_saves(&[(THIS_GAME, 1)]);
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 2)]);
    let said = keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    assert!(said.contains(THIS_GAME));
    let saves = rig.saves();
    assert_eq!(saves.get(THIS_GAME), rig.session_saves().get(THIS_GAME));
    assert_ne!(saves.get(THIS_GAME), baseline.saves.get(THIS_GAME));
    assert_eq!(saves.get(OTHER), baseline.saves.get(OTHER));
    assert_eq!(saves.len(), 2);
}

#[test]
fn progress_made_on_the_real_card_during_the_session_stays_when_this_games_save_is_kept() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1)]);
    // Meanwhile another game was saved on the real card.
    rig.player_saves(&[(NEWER, 7)]);
    let newer = rig.saves().get(NEWER).cloned();
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    let saves = rig.saves();
    assert_eq!(saves.get(NEWER).cloned(), newer);
    assert_eq!(saves.get(THIS_GAME), rig.session_saves().get(THIS_GAME));
    assert_eq!(saves.get(OTHER), baseline.saves.get(OTHER));
}

#[test]
fn recovering_the_intended_save_keeps_another_games_newer_progress() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(ODD, 3)]);
    let before_close = rig.players();
    let said = keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    assert!(
        said.contains(ODD) && said.contains("made under SLUS-21000"),
        "the closing note does not say what the test expects"
    );
    assert!(said.contains("keep-saves --record"));
    assert_eq!(rig.players(), before_close, "nothing written by itself");
    // The recovery copy is a verified Save Manager backup of the session card.
    let session = fs::read(&rig.progress.session_file).unwrap();
    assert!(
        list_backups(&rig.root.join("backups"))
            .iter()
            .any(|b| fs::read(&b.backup_file).unwrap() == session)
    );
    // After the session, the player saves another game on the real card.
    rig.player_saves(&[(NEWER, 7)]);
    let newer = rig.saves().get(NEWER).cloned().unwrap();
    let record = rig.record();
    let (_, list) = recoverable(&record).unwrap();
    assert_eq!(list.len(), 1);
    assert!(!list[0].conflict && !list[0].already_there && !list[0].save.this_game);
    // A whole card would take the newer save off; recovering one save does not.
    assert_eq!(whole_card_losses(&record).unwrap(), [NEWER]);
    let kept = recover_saves(&record, &[ODD.into()], &[], &rig.keeping(&CLOSED, 2_000)).unwrap();
    let saves = rig.saves();
    assert_eq!(saves.get(NEWER), Some(&newer), "the newer progress stays");
    assert_eq!(saves.get(ODD), rig.session_saves().get(ODD));
    assert_eq!(saves.get(OTHER), baseline.saves.get(OTHER));
    // Recovered: no longer offered, and the copy has done its job and gone.
    assert!(recoverable(&record).unwrap().1.is_empty());
    assert!(recover_saves(&record, &[ODD.into()], &[], &rig.keeping(&CLOSED, 3_000)).is_err());
    assert!(
        kept.note.as_deref().unwrap_or_default().contains("removed"),
        "{kept:?}"
    );
    assert!(load_backup(&load_recovery(&record).unwrap().session_backup).is_err());
    // Undo puts the card back as it was just before, newer save included.
    restore::undo_with(&kept.journal, &rig.guard, &CLOSED).unwrap();
    let saves = rig.saves();
    assert_eq!(saves.get(NEWER), Some(&newer));
    assert!(!saves.contains_key(ODD));
}

#[test]
fn a_save_changed_on_both_cards_needs_the_players_choice() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1)]);
    // The real card got its own, different copy of the same save.
    rig.player_saves(&[(THIS_GAME, 9)]);
    let theirs = rig.players();
    let said = keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    assert!(said.contains("also changed"));
    assert_eq!(rig.players(), theirs);
    let record = rig.record();
    assert!(recoverable(&record).unwrap().1[0].conflict);
    let refused = recover_saves(
        &record,
        &[THIS_GAME.into()],
        &[],
        &rig.keeping(&CLOSED, 2_000),
    )
    .unwrap_err();
    assert!(refused.contains("--use-session-copy"), "{refused}");
    assert_eq!(rig.players(), theirs);
    // The player chooses the session's copy; the card's copy is in the backup.
    let kept = recover_saves(
        &record,
        &[THIS_GAME.into()],
        &[THIS_GAME.into()],
        &rig.keeping(&CLOSED, 3_000),
    )
    .unwrap();
    assert_eq!(
        rig.saves().get(THIS_GAME),
        rig.session_saves().get(THIS_GAME)
    );
    assert_eq!(fs::read(kept.previous.unwrap()).unwrap(), theirs);
}

#[test]
fn a_discarded_recovery_removes_its_copy_after_saying_what_goes() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(ODD, 3)]);
    let before = rig.players();
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    let record = rig.record();
    let copy = load_backup(&load_recovery(&record).unwrap().session_backup)
        .unwrap()
        .backup_file;
    let keeping = rig.keeping(&CLOSED, 2_000);
    let (shown, bytes) = discard_removes(&record, &keeping.places(), &keeping.records)
        .unwrap()
        .unwrap();
    assert_eq!(shown, copy);
    assert_eq!(bytes, fs::metadata(&copy).unwrap().len());
    let said = discard(&record, &keeping).unwrap();
    assert!(
        said.contains("removed") && said.contains("MB freed"),
        "{said}"
    );
    assert!(!copy.exists());
    assert_eq!(rig.players(), before, "the card is not changed");
    assert!(recoverable(&record).unwrap().1.is_empty());
    assert!(recover_saves(&record, &[ODD.into()], &[], &rig.keeping(&CLOSED, 3_000)).is_err());
}

#[test]
fn a_deferred_recovery_keeps_its_copy_whatever_the_retention_and_a_finished_one_removes_it() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(ODD, 3)]);
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    let record = rig.record();
    let copy = load_backup(&load_recovery(&record).unwrap().session_backup)
        .unwrap()
        .backup_file;
    // Decide later: even keeping no automatic backups, the copy stays.
    let keeping = rig.keeping(&CLOSED, 2_000);
    let uses = retention::survey(&keeping.places(), &all_holds(&keeping.records));
    retention::prune(&keeping.card_backups, &uses, 0);
    assert!(copy.exists());
    let held = uses.iter().find(|u| u.backup.backup_file == copy).unwrap();
    assert_eq!(held.holds, [retention::Hold::Recovery(record.clone())]);
    assert!(retention::delete(&keeping.card_backups, held).is_err());
    // Recovered and the card verified: the copy has done its job.
    let kept = recover_saves(&record, &[ODD.into()], &[], &rig.keeping(&CLOSED, 3_000)).unwrap();
    assert!(
        kept.note.as_deref().unwrap().contains("removed"),
        "{kept:?}"
    );
    assert!(!copy.exists());
    assert!(rig.saves().contains_key(ODD));
}

#[test]
fn the_whole_card_goes_back_only_against_the_losses_shown() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(ODD, 3)]);
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    rig.player_saves(&[(NEWER, 7)]);
    let before = rig.players();
    let record = rig.record();
    assert!(replace_whole_card(&record, &[], &rig.keeping(&CLOSED, 2_000)).is_err());
    assert_eq!(rig.players(), before);
    let kept = replace_whole_card(&record, &[NEWER.into()], &rig.keeping(&CLOSED, 3_000)).unwrap();
    assert_eq!(rig.players(), fs::read(&rig.progress.session_file).unwrap());
    restore::undo_with(&kept.journal, &rig.guard, &CLOSED).unwrap();
    assert_eq!(rig.players(), before);
}

#[test]
fn nothing_changed_keeps_nothing_and_a_running_emulator_writes_nothing() {
    let rig = Rig::new();
    let before = rig.players();
    let baseline = rig.baseline();
    rig.session(&[]);
    let said = keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    assert!(said.contains("nothing was kept"));
    assert_eq!(fs::read_dir(rig.root.join("backups")).unwrap().count(), 0);

    rig.session(&[(THIS_GAME, 1)]);
    for (n, state) in [EmulatorQuiescence::Running, EmulatorQuiescence::Unknown]
        .into_iter()
        .enumerate()
    {
        let observer = Fixed(state);
        let when = 2_000 + n as u64;
        // Nothing is written; the save waits in a recovery copy instead.
        let said = keep_progress(&rig.progress, &baseline, &rig.keeping(&observer, when)).unwrap();
        assert!(
            said.contains("stopped at an error") && said.contains(THIS_GAME),
            "the closing note does not say what the test expects"
        );
        assert_eq!(rig.players(), before);
    }
    let mut odd = rig.keeping(&CLOSED, 3_000);
    odd.serial = "../x".into();
    assert!(keep_progress(&rig.progress, &baseline, &odd).is_err());
    assert_eq!(rig.players(), before);
}

#[test]
fn waiting_recoveries_are_found_again_from_disk_until_they_are_resolved() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(ODD, 3)]);
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    // As after a restart: everything comes from the folder.
    let listed = waiting_recoveries(&rig.root.join("records"));
    assert_eq!(listed.len(), 1);
    let (recovery, saves) = listed[0].state.as_ref().unwrap();
    assert_eq!(recovery.card, rig.progress.original);
    assert_eq!(saves[0].save.name, ODD);
    assert_eq!(
        saves[0].save.title.as_deref(),
        Some("Shadow of the Colossus")
    );
    assert!(saves[0].save.modified.is_some());
    // A record that cannot be read is shown, not hidden.
    fs::write(rig.root.join("records/0-broken.json"), b"{").unwrap();
    assert_eq!(waiting_recoveries(&rig.root.join("records")).len(), 2);
    fs::remove_file(rig.root.join("records/0-broken.json")).unwrap();
    let record = listed[0].record.clone();
    let records = rig.root.join("records");
    with_work_folder(&records, 2_000, |work| {
        let mut keeping = rig.keeping(&CLOSED, 2_000);
        keeping.work = work.to_path_buf();
        recover_saves(&record, &[ODD.into()], &[], &keeping)
    })
    .unwrap();
    assert!(waiting_recoveries(&records).is_empty());
    // The work folder is gone; the record stays, beside the Undo records.
    let left: Vec<_> = fs::read_dir(&records)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left.contains(&"undo".to_string()) && !left.iter().any(|n| n.starts_with("work-")));
}

#[test]
fn the_record_says_what_was_kept_by_itself_and_what_waits() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1), (ODD, 3)]);
    let said = keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    assert!(said.contains(&format!("Kept {THIS_GAME}")));
    let recovery = load_recovery(&rig.record()).unwrap();
    assert_eq!(recovery.kept_automatically, [THIS_GAME]);
    let waiting: Vec<_> = recovery
        .remaining()
        .iter()
        .map(|s| s.name.clone())
        .collect();
    assert_eq!(waiting, [ODD]);
    let saves = rig.saves();
    assert!(saves.contains_key(THIS_GAME) && !saves.contains_key(ODD));
}

fn undo_record(rig: &Rig) -> PathBuf {
    let mut found: Vec<PathBuf> = fs::read_dir(rig.root.join("records/undo"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    found.sort();
    found.pop().unwrap()
}

#[test]
fn undoing_a_kept_save_after_another_game_was_saved_keeps_that_newer_save() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1)]);
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    // The player then plays another game and saves on the same card.
    rig.player_saves(&[(NEWER, 7)]);
    let newer = rig.saves().get(NEWER).cloned().unwrap();
    let record = undo_record(&rig);
    let (_, states, whole) = undo_status(&record).unwrap();
    assert_eq!(states[0].1, UndoState::Available);
    assert_eq!(whole, UndoAvailability::Available);
    // The card before stays while this Undo can use it, whatever the policy.
    let keeping = rig.keeping(&CLOSED, 2_000);
    let uses = retention::survey(&keeping.places(), &all_holds(&keeping.records));
    let before_backup = load_undo(&record).unwrap().card_before;
    let held = uses
        .iter()
        .find(|u| u.backup.record_file() == before_backup)
        .unwrap();
    assert!(matches!(held.holds[..], [retention::Hold::SaveUndo(_)]));

    with_work_folder(&rig.root.join("records"), 2_000, |work| {
        let mut keeping = rig.keeping(&CLOSED, 2_000);
        keeping.work = work.to_path_buf();
        undo_saves(&record, &[THIS_GAME.into()], &[], &keeping)
    })
    .unwrap();
    let saves = rig.saves();
    assert!(!saves.contains_key(THIS_GAME), "the kept save is undone");
    assert_eq!(saves.get(NEWER), Some(&newer), "the newer save stays");
    assert_eq!(saves.get(OTHER), baseline.saves.get(OTHER));
    assert_eq!(undo_status(&record).unwrap().1[0].1, UndoState::Undone);
    // Nothing left to undo: the card before is free for the retention policy.
    let uses = retention::survey(&keeping.places(), &all_holds(&keeping.records));
    let free = uses
        .iter()
        .find(|u| u.backup.record_file() == before_backup);
    assert!(free.is_none_or(|u| u.holds.is_empty()));
}

#[test]
fn a_kept_save_changed_since_is_undone_only_when_chosen_and_others_stay() {
    let rig = Rig::new();
    rig.player_saves(&[(THIS_GAME, 1)]);
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 2), (NEWER, 5)]);
    // The disc's save is kept by itself; the other code waits.
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    let record = undo_record(&rig);
    // Played again: the kept save changed since.
    rig.player_saves(&[(THIS_GAME, 3)]);
    let played = rig.saves().get(THIS_GAME).cloned().unwrap();
    let (_, states, whole) = undo_status(&record).unwrap();
    assert_eq!(states[0].1, UndoState::ChangedSince);
    assert_eq!(
        whole,
        UndoAvailability::Partly,
        "still possible, with a warning"
    );
    let refused = with_work_folder(&rig.root.join("records"), 2_000, |work| {
        let mut keeping = rig.keeping(&CLOSED, 2_000);
        keeping.work = work.to_path_buf();
        undo_saves(&record, &[THIS_GAME.into()], &[], &keeping)
    })
    .unwrap_err();
    assert!(refused.contains("changed on the card since"), "{refused}");
    assert_eq!(rig.saves().get(THIS_GAME), Some(&played));
    // Chosen anyway: the earlier version comes back; nothing else changes.
    with_work_folder(&rig.root.join("records"), 3_000, |work| {
        let mut keeping = rig.keeping(&CLOSED, 3_000);
        keeping.work = work.to_path_buf();
        undo_saves(&record, &[THIS_GAME.into()], &[THIS_GAME.into()], &keeping)
    })
    .unwrap();
    let saves = rig.saves();
    assert_eq!(saves.get(THIS_GAME), baseline.saves.get(THIS_GAME));
    assert_eq!(saves.get(OTHER), baseline.saves.get(OTHER));
}

/// Owner 2026-12-05: playing on after Keep Progress must not cost the
/// earlier version. The game is played and saved again, more than three
/// automatic backups of the card are made, everything is read again from
/// disk, and the earlier save still comes back.
#[test]
fn the_earlier_save_stays_recoverable_after_playing_on_and_many_backups() {
    let rig = Rig::new();
    rig.player_saves(&[(THIS_GAME, 1)]);
    let baseline = rig.baseline();
    let earlier = baseline.saves.get(THIS_GAME).cloned().unwrap();
    rig.session(&[(THIS_GAME, 2)]);
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    let record = undo_record(&rig);
    let before_backup = load_undo(&record).unwrap().card_before;

    // Played on: the same game saves again, and another game saves too.
    rig.player_saves(&[(THIS_GAME, 3)]);
    let played = rig.saves().get(THIS_GAME).cloned().unwrap();
    // More than three ordinary automatic backups of the card follow.
    let backups = rig.root.join("backups");
    for turn in 0..5u8 {
        rig.player_saves(&[(NEWER, 10 + turn)]);
        let (_, made) = backup_card_reusing(
            &rig.progress.original,
            &backups,
            BackupKind::Automatic,
            &PLENTY,
        )
        .unwrap();
        assert!(made);
    }
    let newer = rig.saves().get(NEWER).cloned().unwrap();
    let keeping = rig.keeping(&CLOSED, 2_000);
    let uses = retention::survey(&keeping.places(), &all_holds(&keeping.records));
    let removed = retention::prune(&backups, &uses, 3);
    assert!(
        removed.len() >= 2,
        "ordinary backups beyond three go: {removed:?}"
    );
    // The card before the merge is protected though the save changed since.
    let uses = retention::survey(&keeping.places(), &all_holds(&keeping.records));
    let held = uses
        .iter()
        .find(|u| u.backup.record_file() == before_backup)
        .expect("the card before the merge is still kept");
    assert!(matches!(held.holds[..], [retention::Hold::SaveUndo(_)]));
    assert!(retention::delete(&backups, held).is_err());

    // As after a restart: everything is read from the folders again.
    let listed = kept_history(&rig.root.join("records"));
    assert_eq!(listed.len(), 1);
    let (_, states, whole) = listed[0].1.clone().unwrap();
    assert_eq!(states[0].1, UndoState::ChangedSince);
    assert_eq!(whole, UndoAvailability::Partly);
    assert!(states[0].1.words().contains("backed up first"));

    let kept = with_work_folder(&rig.root.join("records"), 3_000, |work| {
        let mut keeping = rig.keeping(&CLOSED, 3_000);
        keeping.work = work.to_path_buf();
        undo_saves(&record, &[THIS_GAME.into()], &[THIS_GAME.into()], &keeping)
    })
    .unwrap();
    let saves = rig.saves();
    assert_eq!(
        saves.get(THIS_GAME),
        Some(&earlier),
        "the earlier save is back"
    );
    assert_eq!(
        saves.get(NEWER),
        Some(&newer),
        "the other game's save stays"
    );
    assert_eq!(saves.get(OTHER), baseline.saves.get(OTHER));
    // The progress replaced is in a verified safety copy made first.
    let safety = kept
        .previous
        .expect("a safety copy of the card before the Undo");
    let (_, in_safety) = read_card_with_fingerprints(&safety).unwrap();
    assert_eq!(in_safety.get(THIS_GAME), Some(&played));
    assert!(
        list_backups(&backups)
            .iter()
            .any(|b| b.backup_file == safety)
    );

    // A protected backup goes only when the person chose to, having been
    // shown exactly what is lost.
    rig.player_saves(&[(THIS_GAME, 4)]);
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 5)]);
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 4_000)).unwrap();
    let keeping = rig.keeping(&CLOSED, 5_000);
    let uses = retention::survey(&keeping.places(), &all_holds(&keeping.records));
    let held = uses.iter().find(|u| !u.holds.is_empty()).unwrap();
    assert!(retention::delete_protected(&backups, held, &[]).is_err());
    assert!(held.backup.backup_file.exists());
    assert!(held.holds[0].lost().contains("no longer"));
    retention::delete_protected(&backups, held, &held.holds).unwrap();
    assert!(!held.backup.backup_file.exists());
}

#[test]
fn after_a_shutdown_that_was_not_clean_nothing_is_merged_and_every_save_waits() {
    let mut rig = Rig::new();
    rig.progress.left_by_itself = false;
    let before = rig.players();
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1)]);
    let said = keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    assert!(said.contains("did not shut down normally"));
    assert!(!said.contains("Kept "));
    assert_eq!(rig.players(), before, "the player's card is not written");
    let waiting = waiting_recoveries(&rig.root.join("records"));
    assert_eq!(waiting.len(), 1);
    let (recovery, _) = waiting[0].state.as_ref().unwrap();
    let names: Vec<&str> = recovery
        .remaining()
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(names, [THIS_GAME]);
    assert!(recovery.kept_automatically.is_empty());
    // The player's choice still keeps it, with Undo.
    recover_saves(
        &waiting[0].record,
        &[THIS_GAME.to_string()],
        &[],
        &rig.keeping(&CLOSED, 1_001),
    )
    .unwrap();
    assert_eq!(
        rig.saves().get(THIS_GAME),
        rig.session_saves().get(THIS_GAME)
    );
}

/// A session card damaged by a crash or an interrupted save can read as a
/// card with no saves. That is not "nothing changed": the session folder is
/// the only copy of the progress, so the keeper must not report success.
#[test]
fn a_session_card_that_cannot_be_read_in_full_is_not_reported_as_nothing_changed() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1)]);
    // Damage the directory: the card still parses as a card, with no saves.
    let mut damaged = fs::read(&rig.progress.session_file).unwrap();
    let keep = damaged.len().min(512);
    for byte in &mut damaged[keep..keep + 8192] {
        *byte = 0xFF;
    }
    fs::write(&rig.progress.session_file, &damaged).unwrap();
    let comparison = compare(&baseline, &rig.progress.session_file, SERIAL).unwrap();
    assert!(
        !comparison.trusted && comparison.changed.is_empty(),
        "the damage must make a card that reads as trusted=false with no changes"
    );
    let before = rig.players();
    let refused = keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000))
        .expect_err("a card that could not be read in full is not a success");
    assert!(refused.contains("not read in full"), "{refused}");
    assert!(
        !refused.contains("Memory card"),
        "the caller names the card, once: {refused}"
    );
    assert_eq!(
        rig.players(),
        before,
        "nothing written to the player's card"
    );
    assert!(
        rig.progress.session_file.exists(),
        "the session's copy is still there"
    );

    // A session card that is still exactly the card it began with is a real
    // "nothing changed", readable or not.
    fs::copy(&rig.progress.original, &rig.progress.session_file).unwrap();
    let said = keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_001)).unwrap();
    // The message does not echo `said`: CodeQL (rust/cleartext-logging) treats
    // a panic message built from the keeper's text as a log sink.
    assert!(
        said.contains("nothing was kept"),
        "an unchanged session card is reported as nothing kept"
    );
}

/// The merge is bound to the card version the conflict check read: another
/// emulator saving in between is refused, not overwritten.
#[test]
fn a_merge_is_refused_when_the_card_changed_after_the_conflict_check() {
    let rig = Rig::new();
    rig.session(&[(THIS_GAME, 1)]);
    let (report, _) = read_card_with_fingerprints(&rig.progress.original).unwrap();
    let checked = report.sha256.unwrap();
    // Another emulator finishes saving after the check.
    rig.player_saves(&[(NEWER, 7)]);
    let after = rig.players();
    let refused = merge(
        &rig.progress.session_file,
        &rig.progress.original,
        &[THIS_GAME.to_string()],
        Some(&checked),
        &rig.keeping(&CLOSED, 1_000),
    )
    .unwrap_err();
    assert!(
        refused.contains("changed after it was checked"),
        "{refused}"
    );
    assert_eq!(rig.players(), after, "the newer progress is untouched");
    // Checked again on the card as it is now, it goes through and keeps both.
    let (report, _) = read_card_with_fingerprints(&rig.progress.original).unwrap();
    merge(
        &rig.progress.session_file,
        &rig.progress.original,
        &[THIS_GAME.to_string()],
        report.sha256.as_deref(),
        &rig.keeping(&CLOSED, 1_001),
    )
    .unwrap();
    assert!(rig.saves().contains_key(NEWER) && rig.saves().contains_key(THIS_GAME));
}

#[test]
fn a_card_that_changed_while_a_merge_was_prepared_is_not_overwritten() {
    let rig = Rig::new();
    let seen = card_sha256(&rig.progress.original).unwrap();
    let candidate = rig.with(&rig.progress.original, &[(THIS_GAME, 1)]);
    // The player's card gets another save after the merge read it.
    rig.player_saves(&[(NEWER, 7)]);
    let after = rig.players();
    let refused = put_card(
        &candidate,
        &rig.progress.original,
        Some(&seen),
        &rig.keeping(&CLOSED, 1_000),
    )
    .unwrap_err();
    assert!(refused.contains("changed while"), "{refused}");
    assert_eq!(rig.players(), after, "the newer save is still there");
    // Worked out from the card as it is now, it goes through.
    let seen = card_sha256(&rig.progress.original).unwrap();
    let candidate = rig.with(&rig.progress.original, &[(THIS_GAME, 1)]);
    put_card(
        &candidate,
        &rig.progress.original,
        Some(&seen),
        &rig.keeping(&CLOSED, 1_001),
    )
    .unwrap();
    assert!(rig.saves().contains_key(NEWER) && rig.saves().contains_key(THIS_GAME));
}

#[test]
fn a_recovery_that_cannot_be_shown_still_holds_its_copy() {
    let mut rig = Rig::new();
    rig.progress.left_by_itself = false;
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1)]);
    keep_progress(&rig.progress, &baseline, &rig.keeping(&CLOSED, 1_000)).unwrap();
    let records = rig.root.join("records");
    let record = rig.record();
    let held = recovery_holds(&records);
    assert_eq!(held.len(), 1);
    let copy = held[0].0.clone();
    // The player's card cannot be read: the recovery cannot be shown.
    let card = fs::read(&rig.progress.original).unwrap();
    fs::remove_file(&rig.progress.original).unwrap();
    assert!(waiting_recoveries(&records)[0].state.is_err());
    assert_eq!(recovery_holds(&records), [(copy.clone(), record.clone())]);
    fs::write(&rig.progress.original, card).unwrap();
    // The record itself is damaged but still names its copy.
    let mut loose: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    loose["saves"] = serde_json::json!("damaged");
    fs::write(&record, serde_json::to_vec(&loose).unwrap()).unwrap();
    assert!(load_recovery(&record).is_err());
    assert_eq!(recovery_holds(&records), [(copy, record)]);
}

#[test]
fn a_session_that_never_closed_has_its_saves_offered_and_is_not_removed_before() {
    use crate::cheat_finder::leftovers::UNKEPT_PROGRESS;
    let rig = Rig::new();
    let before = rig.players();
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1)]);
    let folder = rig.root.join("session");
    let note = write_intent(
        &folder,
        &Intent {
            serial: SERIAL.into(),
            cards: vec![IntentCard {
                session_file: rig.progress.session_file.clone(),
                original: rig.progress.original.clone(),
                label: "Memory card 1".into(),
                baseline,
            }],
        },
    )
    .unwrap();
    assert_eq!(note, folder.join(UNKEPT_PROGRESS));
    let said = offer_leftover(&folder, &rig.keeping(&CLOSED, 1_000))
        .unwrap()
        .unwrap();
    assert!(said.contains("did not end normally"), "{said}");
    assert_eq!(rig.players(), before, "the player's card is not written");
    let waiting = waiting_recoveries(&rig.root.join("records"));
    assert_eq!(waiting.len(), 1);
    // Offered once: the note is put aside.
    assert!(!note.exists());
    assert_eq!(
        offer_leftover(&folder, &rig.keeping(&CLOSED, 1_001)),
        Ok(None)
    );
    assert!(
        unreadable_session_cards(&folder).is_empty(),
        "a readable session card is not listed"
    );
    assert_eq!(waiting_recoveries(&rig.root.join("records")).len(), 1);
}

#[test]
fn a_damaged_session_card_left_behind_is_reported_with_its_folder_and_reason_and_kept() {
    let rig = Rig::new();
    let baseline = rig.baseline();
    rig.session(&[(THIS_GAME, 1)]);
    let mut damaged = fs::read(&rig.progress.session_file).unwrap();
    for byte in &mut damaged[512..512 + 8192] {
        *byte = 0xFF;
    }
    fs::write(&rig.progress.session_file, &damaged).unwrap();
    let folder = rig.root.join("session");
    write_intent(
        &folder,
        &Intent {
            serial: SERIAL.into(),
            cards: vec![IntentCard {
                session_file: rig.progress.session_file.clone(),
                original: rig.progress.original.clone(),
                label: "Memory card 1".into(),
                baseline,
            }],
        },
    )
    .unwrap();
    let before = rig.players();
    // Read-only listing, which needs no proof the folder is unused.
    let listed = unreadable_session_cards(&folder);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(listed[0].starts_with("Memory card 1: the session's card was not read in full"));
    assert_eq!(fs::read(&rig.progress.session_file).unwrap(), damaged);
    let why = offer_leftover(&folder, &rig.keeping(&CLOSED, 1_000)).expect_err("not offered");
    assert!(
        why.starts_with("Memory card 1: the session's card was not read in full"),
        "{why}"
    );
    assert_eq!(why.matches("Memory card 1").count(), 1, "{why}");
    assert_eq!(rig.players(), before);
    assert!(
        folder
            .join(crate::cheat_finder::leftovers::UNKEPT_PROGRESS)
            .exists()
    );
    assert_eq!(fs::read(&rig.progress.session_file).unwrap(), damaged);
}
