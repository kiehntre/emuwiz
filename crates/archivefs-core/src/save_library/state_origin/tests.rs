use super::*;
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveSnapshotRequest,
    create_snapshot,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn h(c: char) -> String {
    c.to_string().repeat(64)
}

fn retroarch(build: Option<&str>, core: Option<&str>) -> StateOrigin {
    StateOrigin {
        emulator: StateEmulator::RetroArch,
        emulator_version: Some("1.21.0".into()),
        emulator_executable: None,
        emulator_build_sha256: build.map(Into::into),
        core_path: core.map(|_| PathBuf::from("/cores/core.so")),
        core_sha256: core.map(Into::into),
        core_library_name: core.map(|_| "Core".into()),
        core_version: None,
    }
}

fn unknown(c: &StateCompatibility) -> bool {
    matches!(c, StateCompatibility::Unknown(_))
}

#[test]
fn verified_needs_the_same_fingerprinted_build_and_core_and_nothing_else_is_certified() {
    let (a, c) = (h('a'), h('c'));
    let made = retroarch(Some(&a), Some(&c));
    assert_eq!(
        compatibility(&made, &made.clone()),
        StateCompatibility::Verified
    );
    // Case does not matter; versions never decide.
    let mut upper = retroarch(Some(&a.to_uppercase()), Some(&c.to_uppercase()));
    upper.emulator_version = Some("1.21.0-git".into());
    assert_eq!(compatibility(&made, &upper), StateCompatibility::Verified);
    // Another build of the same RetroArch or core: unknown, not incompatible.
    for now in [
        retroarch(Some(&h('b')), Some(&c)),
        retroarch(Some(&a), Some(&h('d'))),
        retroarch(None, Some(&c)),
        retroarch(Some(&a), None),
        retroarch(Some("aa"), Some(&c)),
    ] {
        assert!(unknown(&compatibility(&made, &now)), "{now:?}");
    }
    // A malformed or missing fingerprint on the record proves nothing, and
    // the version alone never makes a state Verified.
    for recorded in [
        retroarch(Some("aa"), Some(&c)),
        retroarch(Some(&a), None),
        retroarch(None, None),
    ] {
        assert!(
            unknown(&compatibility(&recorded, &recorded.clone())),
            "{recorded:?}"
        );
    }
    let fs_uae = |build: Option<String>| StateOrigin {
        emulator: StateEmulator::FsUae,
        ..retroarch(build.as_deref(), None)
    };
    assert!(unknown(&compatibility(&fs_uae(None), &fs_uae(None))));
    assert_eq!(
        compatibility(&fs_uae(Some(a.clone())), &fs_uae(Some(a.clone()))),
        StateCompatibility::Verified
    );
    // Another emulator, or another core: known incompatible.
    let mut other_core = made.clone();
    other_core.core_library_name = Some("Other".into());
    for now in [fs_uae(Some(a.clone())), other_core] {
        assert!(
            matches!(
                compatibility(&made, &now),
                StateCompatibility::Incompatible(_)
            ),
            "{now:?}"
        );
    }
}

#[test]
fn the_installed_build_is_hashed_again_and_a_missing_core_proves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("retroarch");
    let core = dir.path().join("core_libretro.so");
    fs::write(&exe, b"retroarch build 1").unwrap();
    fs::write(&core, b"core build 1").unwrap();
    let mut made = retroarch(None, None);
    made.emulator_executable = Some(exe.clone());
    made.core_path = Some(core.clone());
    let made = as_installed_now(&made).unwrap();
    assert!(made.fingerprinted());
    assert_eq!(
        compatibility(&made, &as_installed_now(&made).unwrap()),
        StateCompatibility::Verified
    );
    fs::write(&exe, b"retroarch build 2").unwrap();
    assert!(unknown(&compatibility(
        &made,
        &as_installed_now(&made).unwrap()
    )));
    fs::write(&exe, b"retroarch build 1").unwrap();
    // A core fingerprint with no core file, or a RetroArch state without a
    // core: nothing to look at, so no "now" at all.
    let mut no_core_path = made.clone();
    no_core_path.core_path = None;
    assert_eq!(as_installed_now(&no_core_path), None);
    no_core_path.core_sha256 = None;
    assert_eq!(as_installed_now(&no_core_path), None);
    fs::remove_file(&core).unwrap();
    assert_eq!(as_installed_now(&made), None);
    let mut bare = made.clone();
    bare.emulator_executable = None;
    assert_eq!(as_installed_now(&bare), None);
}

fn state_snapshot(dir: &Path, emulator: &str, name: &str, bytes: &[u8]) -> SaveSnapshot {
    let state = dir.join("states").join(name);
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    fs::write(&state, bytes).unwrap();
    create_snapshot(&SaveSnapshotRequest {
        location: SaveLocation {
            path: state,
            emulator: Some(emulator.into()),
            profile: None,
            artifact_type: SaveArtifactType::SaveState,
            provenance: SaveProvenance::EmulatorProfile,
        },
        game_identity: Some("g".into()),
        platform: None,
        storage_root: dir.join("snapshots"),
        available_space_bytes: None,
        snapshot_id: None,
        now_unix_seconds: Some(5),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap()
}

fn installed(dir: &Path) -> StateOrigin {
    let exe = dir.join("retroarch");
    let core = dir.join("core_libretro.so");
    fs::write(&exe, b"retroarch build 1").unwrap();
    fs::write(&core, b"core build 1").unwrap();
    let mut origin = retroarch(None, None);
    origin.emulator_executable = Some(exe);
    origin.core_path = Some(core);
    origin.core_library_name = Some("Core".into());
    as_installed_now(&origin).unwrap()
}

fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

#[test]
fn only_states_written_during_an_emuwiz_run_are_recorded_and_only_for_their_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let origin = installed(dir.path());
    let states = dir.path().join("states");
    fs::create_dir_all(&states).unwrap();
    let old = states.join("game.state1");
    let new = states.join("game.state2");
    fs::write(&old, b"older state").unwrap();
    fs::write(&new, b"state from this run").unwrap();
    let launched = SystemTime::now();
    // The older state predates the launch.
    fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(launched - Duration::from_secs(600))
        .unwrap();
    let link = states.join("game.state3");
    std::os::unix::fs::symlink(&new, &link).unwrap();
    let all = [old.clone(), new.clone(), link, states.join("missing.state")];
    // Without fingerprints nothing is recorded.
    let bare = retroarch(None, None);
    assert!(record_after_run(&records, &all, &bare, false, seconds(launched), 9).is_err());
    assert_eq!(
        record_after_run(&records, &all, &origin, true, seconds(launched), 9).unwrap(),
        1
    );
    assert_eq!(
        compatibility_of_path(&records, &new, Some(&origin)),
        StateCompatibility::Verified
    );
    assert!(unknown(&compatibility_of_path(
        &records,
        &old,
        Some(&origin)
    )));
    // The run had cheats on: recorded and shown, compatibility unchanged.
    let new_sha = state_sha256(&new).unwrap();
    assert!(record_for_sha(&records, &new_sha).unwrap().made_with_cheats);
    // Played on: other bytes, no record.
    fs::write(&new, b"played on").unwrap();
    assert!(unknown(&compatibility_of_path(
        &records,
        &new,
        Some(&origin)
    )));
    // A record for other bytes, or behind a link, is never read; nothing
    // partial is left behind.
    let entries: Vec<_> = fs::read_dir(&records).unwrap().flatten().collect();
    assert_eq!(entries.len(), 1);
    let path = entries[0].path();
    let mut record = load(&path).unwrap();
    let sha = record.state_sha256.clone();
    record.state_sha256 = h('0');
    save(&path, &record).unwrap();
    assert_eq!(recorded_for_sha(&records, &sha), None);
    record.state_sha256 = sha.clone();
    let elsewhere = dir.path().join("elsewhere.json");
    save(&elsewhere, &record).unwrap();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert_eq!(recorded_for_sha(&records, &sha), None);
    assert!(
        !fs::read_dir(&records)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("partial"))
    );
}

#[test]
fn a_kept_state_is_gated_by_its_record_and_try_restore_is_only_what_was_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let origin = installed(dir.path());
    let snapshot = state_snapshot(dir.path(), "RetroArch", "game.state", b"state");
    let gate = gate_now(&records, &snapshot, false);
    assert!(unknown(&gate.compatibility) && !gate.try_unknown);
    assert!(gate_now(&records, &snapshot, true).try_unknown);
    let launched = seconds(SystemTime::now()) - 5;
    record_after_run(
        &records,
        std::slice::from_ref(&snapshot.manifest.original_save_path),
        &origin,
        false,
        launched,
        9,
    )
    .unwrap();
    assert_eq!(
        gate_now(&records, &snapshot, false).compatibility,
        StateCompatibility::Verified
    );
    assert!(!made_with_cheats(&records, &snapshot));
    // RetroArch updated in place since: unknown again, never certified.
    fs::write(origin.emulator_executable.as_ref().unwrap(), b"build 2").unwrap();
    assert!(unknown(&gate_now(&records, &snapshot, false).compatibility));
}

#[test]
fn an_fs_uae_state_beside_disk_overlays_is_never_put_back_on_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let snapshot = state_snapshot(dir.path(), "fs-uae", "Saved State 1.uss", b"uss");
    let folder = snapshot.manifest.original_save_path.parent().unwrap();
    fs::write(folder.join("Saved State 2.uss"), b"other slot").unwrap();
    assert!(unknown(&gate_now(&records, &snapshot, true).compatibility));
    fs::write(folder.join("Turrican II.sdf"), b"overlay").unwrap();
    assert!(matches!(
        gate_now(&records, &snapshot, true).compatibility,
        StateCompatibility::Incompatible(_)
    ));
}
