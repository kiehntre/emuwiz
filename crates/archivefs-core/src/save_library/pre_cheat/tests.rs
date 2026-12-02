use super::*;
use crate::memory_card_inventory::restore_guard::ProcScanQuiescence;
use crate::save_library::storage::Mounts;
use crate::save_snapshots::{
    SaveArtifactType, SaveProvenance, SaveRestoreRefusal, StateCompatibility, create_snapshot,
    list_single_file_restore_receipts,
};
use std::fs;
use std::path::PathBuf;

const GAME: &str = "LooseRomSha256:abc";

struct World {
    dir: tempfile::TempDir,
    save: PathBuf,
    root: PathBuf,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    let save = base.join("saves/game.srm");
    fs::create_dir_all(save.parent().unwrap()).unwrap();
    fs::write(&save, b"before cheats").unwrap();
    let root = base.join("snapshots");
    World { dir, save, root }
}

fn location(path: &Path, kind: SaveArtifactType) -> SaveLocation {
    SaveLocation {
        path: path.to_path_buf(),
        emulator: Some("RetroArch".into()),
        profile: Some("profile".into()),
        artifact_type: kind,
        provenance: SaveProvenance::EmulatorProfile,
    }
}

fn sram(w: &World) -> SaveLocation {
    location(&w.save, SaveArtifactType::Sram)
}

/// A fake process table; `processes` are (pid, comm, cmdline).
fn processes(w: &World, name: &str, processes: &[(&str, &str, &[u8])]) -> ProcScanQuiescence {
    let root = w.dir.path().join(name);
    fs::create_dir_all(&root).unwrap();
    for (pid, comm, cmdline) in processes {
        let base = root.join(pid);
        fs::create_dir_all(base.join("fd")).unwrap();
        fs::write(base.join("comm"), format!("{comm}\n")).unwrap();
        fs::write(base.join("cmdline"), cmdline).unwrap();
        fs::write(base.join("status"), "State:\tS (sleeping)\n").unwrap();
    }
    ProcScanQuiescence::with_root(root)
}

fn closed(w: &World) -> ProcScanQuiescence {
    processes(w, "closed", &[("10", "bash", b"/bin/bash\0")])
}

fn protect_now(
    w: &World,
    at: &SaveLocation,
    observer: &dyn QuiescenceProvider,
) -> Result<Protection, String> {
    protect(
        StateEmulator::RetroArch,
        at,
        GAME,
        Some("Game Boy".into()),
        &w.root,
        &Guard::default(),
        observer,
    )
}

fn snapshots(w: &World) -> usize {
    list_snapshots(&w.root).snapshots.len()
}

#[test]
fn a_save_is_kept_verified_once_and_again_only_when_it_changed() {
    let w = world();
    let observer = closed(&w);
    let first = protect_now(&w, &sram(&w), &observer).unwrap();
    let Protection::Made(made) = &first else {
        panic!("{first:?}")
    };
    assert!(is_pre_cheat(made));
    crate::save_snapshots::verify_snapshot(made).unwrap();
    // Unchanged: the same snapshot, nothing new on disk.
    let again = protect_now(&w, &sram(&w), &observer).unwrap();
    assert_eq!(again, Protection::Reused(made.clone()));
    assert_eq!(snapshots(&w), 1);
    // Played on: a new one.
    fs::write(&w.save, b"after some play").unwrap();
    let changed = protect_now(&w, &sram(&w), &observer).unwrap();
    assert!(matches!(&changed, Protection::Made(new) if new != made && is_pre_cheat(new)));
    assert_eq!(snapshots(&w), 2);
    // Nothing is ever put back by protecting.
    assert_eq!(fs::read(&w.save).unwrap(), b"after some play");
}

#[test]
fn only_pre_cheat_snapshots_count_and_an_ordinary_one_is_not_reused() {
    let w = world();
    let ordinary = create_snapshot(&SaveSnapshotRequest {
        location: sram(&w),
        game_identity: Some(GAME.into()),
        platform: None,
        storage_root: w.root.clone(),
        available_space_bytes: None,
        snapshot_id: Some("manual".into()),
        now_unix_seconds: Some(1),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    assert!(!is_pre_cheat(&ordinary));
    assert!(newest(&w.root, &sram(&w), GAME).is_none());
    let made = protect_now(&w, &sram(&w), &closed(&w)).unwrap();
    assert!(matches!(made, Protection::Made(_)));
    let newest = newest(&w.root, &sram(&w), GAME).unwrap();
    assert!(is_pre_cheat(&newest.snapshot));
    // Another game's identity never sees it.
    assert!(super::newest(&w.root, &sram(&w), "LooseRomSha256:other").is_none());
}

#[test]
fn no_save_yet_is_nothing_to_protect_and_nothing_is_made() {
    let w = world();
    fs::remove_file(&w.save).unwrap();
    assert_eq!(
        protect_now(&w, &sram(&w), &closed(&w)).unwrap(),
        Protection::NothingToProtect
    );
    assert!(!w.root.exists());
}

#[test]
fn a_running_retroarch_with_its_own_config_is_seen_and_nothing_is_made() {
    let w = world();
    let observer = processes(
        &w,
        "running",
        &[(
            "11",
            "retroarch",
            b"/usr/bin/retroarch\0--config\0/elsewhere/session/scratch/config/retroarch.cfg\0-L\0core.so\0game.gb\0",
        )],
    );
    let refused = protect_now(&w, &sram(&w), &observer).unwrap_err();
    assert!(refused.contains("running"), "{refused}");
    assert_eq!(snapshots(&w), 0);
    assert_eq!(fs::read(&w.save).unwrap(), b"before cheats");
}

#[test]
fn a_save_on_remote_storage_is_refused_before_it_is_read() {
    let w = world();
    let line = |id: u64, point: &Path, kind: &str, source: &str| {
        let point = point.to_str().unwrap().replace(' ', "\\040");
        format!("{id} 1 0:{id} / {point} rw,relatime shared:1 - {kind} {source} rw\n")
    };
    let mut table = line(1, Path::new("/"), "ext4", "/dev/a");
    table += &line(2, w.save.parent().unwrap(), "fuse", "FuseMount");
    let guard = Guard {
        fixed: Some(Mounts::parse(table.as_bytes())),
    };
    let refused = protect(
        StateEmulator::RetroArch,
        &sram(&w),
        GAME,
        None,
        &w.root,
        &guard,
        &closed(&w),
    )
    .unwrap_err();
    assert!(!refused.is_empty());
    assert!(!w.root.exists());
}

#[test]
fn restore_pre_cheat_save_puts_it_back_and_undo_returns_the_later_one() {
    let w = world();
    let observer = closed(&w);
    protect_now(&w, &sram(&w), &observer).unwrap();
    fs::write(&w.save, b"cheated progress").unwrap();
    let entry = newest(&w.root, &sram(&w), GAME).unwrap();
    assert_eq!(
        restore_refusal(&entry, StateEmulator::RetroArch, &observer, None),
        None
    );
    let confirmed = preview(&entry, StateEmulator::RetroArch, &observer, None);
    let options = SaveRestoreApplyOptions {
        backup_root: w.dir.path().join("restore-backups"),
        receipt_root: w.dir.path().join("restore-receipts"),
        now_unix_seconds: 500,
    };
    let done = restore(
        &entry,
        &confirmed,
        StateEmulator::RetroArch,
        &observer,
        None,
        &options,
    )
    .unwrap();
    assert!(!done.opened_during_restore);
    assert_eq!(fs::read(&w.save).unwrap(), b"before cheats");
    let receipts = list_single_file_restore_receipts(&options.receipt_root, &options.backup_root);
    assert_eq!(receipts.len(), 1);
    undo(&receipts[0], StateEmulator::RetroArch, &observer).unwrap();
    assert_eq!(fs::read(&w.save).unwrap(), b"cheated progress");
}

#[test]
fn a_restore_is_refused_with_a_reason_while_retroarch_runs() {
    let w = world();
    protect_now(&w, &sram(&w), &closed(&w)).unwrap();
    fs::write(&w.save, b"cheated progress").unwrap();
    let entry = newest(&w.root, &sram(&w), GAME).unwrap();
    let running = processes(
        &w,
        "running",
        &[("12", "retroarch", b"/usr/bin/retroarch\0")],
    );
    let why = restore_refusal(&entry, StateEmulator::RetroArch, &running, None).unwrap();
    assert_eq!(why, SaveRestoreRefusal::EmulatorRunning.to_string());
    assert_eq!(fs::read(&w.save).unwrap(), b"cheated progress");
}

fn gate(compatibility: StateCompatibility, try_unknown: bool) -> StateRestoreGate {
    StateRestoreGate {
        compatibility,
        try_unknown,
    }
}

fn state_world() -> (World, SaveLocation) {
    let w = world();
    let state = w.save.with_file_name("game.state1");
    fs::write(&state, b"state before cheats").unwrap();
    let at = location(&state, SaveArtifactType::SaveState);
    (w, at)
}

fn options(w: &World) -> SaveRestoreApplyOptions {
    SaveRestoreApplyOptions {
        backup_root: w.dir.path().join("restore-backups"),
        receipt_root: w.dir.path().join("restore-receipts"),
        now_unix_seconds: 600,
    }
}

#[test]
fn a_verified_state_goes_back_and_undo_returns_the_later_one() {
    let (w, at) = state_world();
    let observer = closed(&w);
    protect_now(&w, &at, &observer).unwrap();
    fs::write(&at.path, b"state after cheats").unwrap();
    let entry = newest(&w.root, &at, GAME).unwrap();
    let verified = gate(StateCompatibility::Verified, false);
    let r = StateEmulator::RetroArch;
    assert_eq!(restore_refusal(&entry, r, &observer, Some(&verified)), None);
    let confirmed = preview(&entry, r, &observer, Some(&verified));
    let done = restore(
        &entry,
        &confirmed,
        r,
        &observer,
        Some(&verified),
        &options(&w),
    )
    .unwrap();
    assert!(!done.opened_during_restore);
    assert_eq!(fs::read(&at.path).unwrap(), b"state before cheats");
    // Its Undo is listed with the others and returns the later state.
    let o = options(&w);
    let receipts = list_single_file_restore_receipts(&o.receipt_root, &o.backup_root);
    assert_eq!(receipts.len(), 1);
    undo(&receipts[0], r, &observer).unwrap();
    assert_eq!(fs::read(&at.path).unwrap(), b"state after cheats");
}

#[test]
fn an_unknown_state_needs_try_restore_and_an_incompatible_or_ungated_one_is_never_written() {
    let (w, at) = state_world();
    let observer = closed(&w);
    protect_now(&w, &at, &observer).unwrap();
    fs::write(&at.path, b"state after cheats").unwrap();
    let entry = newest(&w.root, &at, GAME).unwrap();
    let r = StateEmulator::RetroArch;
    let unknown = || StateCompatibility::Unknown("no record".into());
    let tried = gate(unknown(), true);
    // A preview confirmed with Try restore, applied with a gate decided again.
    let good = preview(&entry, r, &observer, Some(&tried));
    assert!(good.ready(), "{:?}", good.refusals);
    for (state, says) in [
        (Some(gate(unknown(), false)), "Try restore"),
        (
            Some(gate(
                StateCompatibility::Incompatible("another core".into()),
                true,
            )),
            "another core",
        ),
        (None, "compatibility checks"),
    ] {
        let why = restore_refusal(&entry, r, &observer, state.as_ref()).unwrap();
        assert!(why.contains(says), "{why}");
        let refused = restore(&entry, &good, r, &observer, state.as_ref(), &options(&w));
        assert!(
            matches!(refused, Err(SaveRestoreError::Refused(_))),
            "{refused:?}"
        );
        assert_eq!(fs::read(&at.path).unwrap(), b"state after cheats");
        assert!(!options(&w).backup_root.exists());
    }
    // Try restore itself: backed up first, put back, and undoable.
    restore(&entry, &good, r, &observer, Some(&tried), &options(&w)).unwrap();
    assert_eq!(fs::read(&at.path).unwrap(), b"state before cheats");
    let o = options(&w);
    let receipts = list_single_file_restore_receipts(&o.receipt_root, &o.backup_root);
    undo(&receipts[0], r, &observer).unwrap();
    assert_eq!(fs::read(&at.path).unwrap(), b"state after cheats");
}

fn retroarch_root(
    folder: &Path,
    id: &str,
) -> crate::persistent_state_inventory::PersistentStateRoot {
    // As the SRAM-origin inventory adds RetroArch's saves folder.
    let mut root = crate::persistent_state_inventory::PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        folder,
        Some(crate::persistent_state_inventory::PersistentStateType::NativeSave),
    );
    root.installation = Some(crate::persistent_state_inventory::StateInstallation {
        installation_id: id.into(),
        executable: None,
        version: None,
        profile: None,
        firmware_context: None,
        selected: true,
    });
    root
}

fn among(
    roots: &[crate::persistent_state_inventory::PersistentStateRoot],
    path: &Path,
) -> Result<SaveLocation, String> {
    let inventory = crate::persistent_state_inventory::inventory_persistent_state(roots);
    location_among(
        &inventory,
        StateEmulator::RetroArch,
        path,
        SaveArtifactType::Sram,
    )
}

#[test]
fn a_save_file_is_named_as_the_saves_page_names_it() {
    let w = world();
    let folder = w.save.parent().unwrap();
    let found = among(&[retroarch_root(folder, "retroarch-main")], &w.save).unwrap();
    assert_eq!(found.path, w.save);
    assert_eq!(found.emulator.as_deref(), Some("RetroArch"));
    assert_eq!(found.profile.as_deref(), Some("retroarch-main"));
    assert_eq!(found.provenance, SaveProvenance::ConfiguredPath);
    // A snapshot made with it is restorable from the page: no setup conflict.
    protect_now(&w, &found, &closed(&w)).unwrap();
    let entry = newest(&w.root, &found, GAME).unwrap();
    assert!(entry.compatible(), "{:?}", entry.compatibility_conflicts);
}

#[test]
fn a_file_outside_known_folders_or_under_two_profiles_is_refused() {
    let w = world();
    let folder = w.save.parent().unwrap();
    let elsewhere = w.dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let unknown = among(&[retroarch_root(&elsewhere, "a")], &w.save).unwrap_err();
    assert!(
        unknown.contains("not in a save folder EmuWiz knows"),
        "{unknown}"
    );
    let twice = among(
        &[retroarch_root(folder, "a"), retroarch_root(folder, "b")],
        &w.save,
    );
    assert!(twice.unwrap_err().contains("more than one"));
}

#[test]
fn a_state_is_named_by_the_innermost_root_that_holds_it() {
    let w = world();
    let folder = w.save.parent().unwrap();
    let state = folder.join("states/game.state1");
    let roots = [
        retroarch_root(folder.parent().unwrap(), "outer"),
        retroarch_root(folder, "inner"),
    ];
    let found = state_location(&roots, StateEmulator::RetroArch, &state);
    assert_eq!(found.profile.as_deref(), Some("inner"));
    assert_eq!(found.artifact_type, SaveArtifactType::SaveState);
    let loose = state_location(
        &roots,
        StateEmulator::RetroArch,
        Path::new("/other/x.state"),
    );
    assert_eq!(loose.profile, None);
}

#[test]
fn a_snapshot_from_another_profile_is_not_reused_and_a_new_one_is_made() {
    let w = world();
    let observer = closed(&w);
    let mut old = sram(&w);
    old.profile = Some("old-profile".into());
    let Protection::Made(first) = protect_now(&w, &old, &observer).unwrap() else {
        panic!("first protection")
    };
    // Same file, same bytes, but the remembered profile changed.
    let now = sram(&w);
    let second = protect_now(&w, &now, &observer).unwrap();
    let Protection::Made(second) = second else {
        panic!("reused a snapshot from another profile: {second:?}")
    };
    assert_ne!(second, first);
    let entry = newest(&w.root, &now, GAME).unwrap();
    assert_eq!(entry.snapshot, second);
    assert!(entry.compatible());
    // Another emulator name: not reused either.
    let mut other = sram(&w);
    other.emulator = Some("Other".into());
    assert!(matches!(
        protect_now(&w, &other, &observer).unwrap(),
        Protection::Made(_)
    ));
}

#[test]
fn a_save_its_own_game_rewrote_is_kept_again_but_any_other_doubt_refuses() {
    use crate::sram_provenance::*;
    let w = world();
    let folder = w.save.parent().unwrap();
    let mut inventory =
        crate::persistent_state_inventory::inventory_persistent_state(&[retroarch_root(
            folder,
            "retroarch-main",
        )]);
    let stamp = Stamp {
        device: 1,
        inode: 2,
        size: 4,
        modified: 0,
        modified_ns: 0,
        changed: 0,
        changed_ns: 0,
        links: 1,
        mode: 0o100600,
        uid: 1,
    };
    let object = Object {
        path: w.save.clone(),
        stamp,
        sha256: "aa".into(),
    };
    let i = inventory
        .records
        .iter()
        .position(|r| r.path == w.save)
        .expect("listed");
    inventory.records[i].sram_origin = Some(SramOrigin {
        state: OriginState::NeedsReview,
        session: "s".into(),
        context: Context {
            cartridge: object.clone(),
            cartridge_identity: crate::game_identity::IdentityEvidence {
                kind: crate::game_identity::IdentityKind::LooseRomSha256,
                status: crate::game_identity::IdentityStatus::Verified,
                value: Some("aa".into()),
                confidence: crate::game_identity::IdentityConfidence::ExactBytes,
                provenance: crate::game_identity::IdentityProvenance {
                    archive_path: object.path.clone(),
                    member_path: None,
                    member_index: None,
                    method: "fixture".into(),
                },
                diagnostic: String::new(),
            },
            core: object.clone(),
            executable: object.clone(),
            scope: Scope {
                selected_executable: object.path.clone(),
                selected_core: object.path.clone(),
                configuration: object.clone(),
                saves: folder.to_path_buf(),
                saves_identity: DirectoryIdentity {
                    device: 1,
                    inode: 3,
                },
                profile: "Native/User".into(),
            },
        },
        artifact: object.clone(),
        explanation: "Save bytes differ from the captured artifact.".into(),
        rewritten_since: true,
    });
    inventory.records[i].warnings = vec![format!(
        "{ORIGIN_REVIEW_WARNING}Save bytes differ from the captured artifact."
    )];
    let at = |inventory: &crate::persistent_state_inventory::PersistentStateInventory,
              path: &Path| {
        location_among(
            inventory,
            StateEmulator::RetroArch,
            path,
            SaveArtifactType::Sram,
        )
    };
    // Its own game rewrote it (a cheat run): kept again.
    assert_eq!(at(&inventory, &w.save).unwrap().path, w.save);
    // One more doubt: refused.
    inventory.records[i].warnings.push("another doubt".into());
    assert!(at(&inventory, &w.save).is_err());
    // Not marked as rewritten by its own game: refused.
    inventory.records[i].warnings.truncate(1);
    inventory.records[i]
        .sram_origin
        .as_mut()
        .unwrap()
        .rewritten_since = false;
    assert!(at(&inventory, &w.save).is_err());
    // A file no folder lists is refused with the named reason.
    assert!(
        at(&inventory, &folder.join("elsewhere.srm"))
            .unwrap_err()
            .ends_with(NOT_LISTED)
    );
}
