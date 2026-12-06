use super::*;
use crate::memory_card_inventory::restore_guard::CardWriteLease;
use crate::save_snapshots::list_single_file_restore_receipts;
use crate::save_snapshots::single_file_guard::undo_single_file_guarded;
use crate::save_snapshots::tree_restore::safety::{DirectorySaveBinding, EmulatorQuiescence};

/// The emulator is proved closed.
struct Closed;
impl QuiescenceProvider for Closed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
    fn observe_under_card_lease(
        &self,
        _: &DirectorySaveBinding,
        _: &CardWriteLease,
    ) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
}

struct World {
    dir: tempfile::TempDir,
    saves: PathBuf,
    discs: Vec<PathBuf>,
    playlist: PathBuf,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let saves = dir.path().join("saves/PCSX-ReARMed");
        fs::create_dir_all(&saves).unwrap();
        let games = dir.path().join("games");
        fs::create_dir_all(&games).unwrap();
        let discs: Vec<PathBuf> = (1..=2)
            .map(|n| {
                let disc = games.join(format!("Quest (Disc {n}).cue"));
                fs::write(&disc, b"cue").unwrap();
                disc
            })
            .collect();
        let playlist = dir.path().join("playlists/abc123.m3u");
        Self {
            dir,
            saves,
            discs,
            playlist,
        }
    }
    fn save(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.saves.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
    fn answers(&self) -> PathBuf {
        self.dir.path().join("answers.json")
    }
    fn roots(&self) -> CarryRoots {
        CarryRoots {
            snapshots: self.dir.path().join("data/snapshots"),
            backups: self.dir.path().join("data/restore-backups"),
            receipts: self.dir.path().join("data/restore-receipts"),
        }
    }
    fn check(&self, earlier: &[String]) -> DiscSaveCheck {
        check_disc_saves(
            &self.saves,
            &self.playlist,
            &self.discs,
            earlier,
            &self.answers(),
        )
    }
}

#[test]
fn a_disc_named_save_is_offered_and_carried_over_verified_with_undo() {
    let world = World::new();
    let original = world.save("Quest (Disc 1).srm", b"progress on disc 1");
    let check = world.check(&[]);
    assert_eq!(check.target, world.saves.join("abc123.srm"));
    assert!(check.current.is_none());
    assert_eq!(check.offered.len(), 1);
    assert_eq!(check.offered[0].label, "Disc 1 save");

    let receipt = carry_over(
        &check,
        &check.offered[0],
        &world.roots(),
        "quest",
        &Closed,
        100,
    )
    .expect("carried");
    assert_eq!(fs::read(&check.target).unwrap(), b"progress on disc 1");
    assert!(receipt.target_was_missing);
    // The original is kept exactly as it was.
    assert_eq!(fs::read(&original).unwrap(), b"progress on disc 1");
    // The Saves page lists the receipt, so its Undo is offered there.
    let roots = world.roots();
    let listed = list_single_file_restore_receipts(&roots.receipts, &roots.backups);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].target_binding.target_path, check.target);
    // After carrying, Play asks nothing more about the same save.
    assert!(!world.check(&[]).asks());
    // Undo takes the copy away again; the original stays.
    undo_single_file_guarded(&listed[0], StateEmulator::RetroArch, &Closed).expect("undone");
    assert!(!check.target.exists());
    assert_eq!(fs::read(&original).unwrap(), b"progress on disc 1");
}

#[test]
fn two_different_saves_are_both_offered_and_the_playlist_save_is_backed_up() {
    let world = World::new();
    world.save("abc123.srm", b"playlist progress");
    world.save("Quest (Disc 1).srm", b"disc 1 progress");
    world.save("Quest (Disc 2).srm", b"disc 2 progress");
    let check = world.check(&[]);
    assert_eq!(
        check.current.as_ref().map(|c| c.size_bytes),
        Some(b"playlist progress".len() as u64)
    );
    assert_eq!(check.offered.len(), 2, "every different save is shown");
    let chosen = check.offered[1].clone();
    let receipt =
        carry_over(&check, &chosen, &world.roots(), "quest", &Closed, 100).expect("carried");
    assert!(!receipt.target_was_missing);
    assert!(
        receipt.backup_snapshot_path.is_some(),
        "the replaced save is backed up first"
    );
    assert_eq!(fs::read(&check.target).unwrap(), b"disc 2 progress");
    undo_single_file_guarded(&receipt, StateEmulator::RetroArch, &Closed).expect("undone");
    assert_eq!(fs::read(&check.target).unwrap(), b"playlist progress");
}

#[test]
fn identical_saves_ask_nothing_and_a_kept_answer_is_remembered() {
    let world = World::new();
    world.save("abc123.srm", b"same");
    world.save("Quest (Disc 1).srm", b"same");
    assert!(
        !world.check(&[]).asks(),
        "a copy of the playlist save is not a choice"
    );
    world.save("Quest (Disc 2).srm", b"other");
    let check = world.check(&[]);
    assert_eq!(check.offered.len(), 1);
    record_answer(&world.answers(), &check).unwrap();
    assert!(!world.check(&[]).asks());
    // Changed contents are a new save: asked again.
    world.save("Quest (Disc 2).srm", b"newer");
    assert!(world.check(&[]).asks());
}

/// A disc save identical to the playlist save is not shown; once the person
/// carries another save over it, that disc save must not be asked about at
/// the next Play (acceptance 2026-12-06, Blue restart).
#[test]
fn after_a_carry_over_the_replaced_contents_are_not_asked_about_again() {
    let world = World::new();
    world.save("abc123.srm", b"empty card");
    world.save("Quest (Disc 1).srm", b"empty card");
    world.save("setidname.srm", b"real progress");
    let earlier = vec!["setidname".to_string()];
    let check = world.check(&earlier);
    assert_eq!(check.offered.len(), 1);
    carry_over(
        &check,
        &check.offered[0],
        &world.roots(),
        "quest",
        &Closed,
        100,
    )
    .expect("carried");
    record_answer(&world.answers(), &check).unwrap();
    assert!(!world.check(&earlier).asks(), "nothing left to decide");
}

/// ORACLE condition 2: when the playlist name has no save, the save under
/// the set's earlier names (set-id form, old path digest) is offered.
#[test]
fn a_save_under_an_earlier_playlist_name_is_offered_when_the_new_name_has_none() {
    let world = World::new();
    world.save("setidname.srm", b"before the discs were verified");
    world.save("oldpathdigest.srm", b"old digest progress");
    let earlier = vec!["setidname".to_string(), "oldpathdigest".to_string()];
    let check = world.check(&earlier);
    let labels: Vec<_> = check.offered.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(labels, ["earlier playlist save", "earlier playlist save"]);
    // Never moved by the check itself.
    assert!(world.saves.join("setidname.srm").exists());
    assert!(!check.target.exists());
    // RetroArch made an empty save under the new name at a "Not now" start
    // (seen in acceptance 2026-12-06): the earlier progress is still offered.
    world.save("abc123.srm", b"empty card");
    assert_eq!(world.check(&earlier).offered.len(), 2);
    // A copy of the playlist save under an earlier name is not a choice.
    world.save("abc123.srm", b"old digest progress");
    let labels = world.check(&earlier).offered.len();
    assert_eq!(labels, 1);
}

#[test]
fn a_save_that_changed_after_it_was_shown_is_not_carried() {
    let world = World::new();
    world.save("Quest (Disc 1).srm", b"first");
    let check = world.check(&[]);
    world.save("Quest (Disc 1).srm", b"changed meanwhile");
    let error = carry_over(
        &check,
        &check.offered[0],
        &world.roots(),
        "quest",
        &Closed,
        100,
    )
    .unwrap_err();
    assert!(error.contains("changed"), "{error}");
    assert!(!check.target.exists());
}
