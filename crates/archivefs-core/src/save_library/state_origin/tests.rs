use super::*;
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveSnapshotRequest,
    create_snapshot,
};

fn retroarch(build: Option<&str>, version: Option<&str>, core: Option<&str>) -> StateOrigin {
    StateOrigin {
        emulator: StateEmulator::RetroArch,
        emulator_version: version.map(Into::into),
        emulator_executable: None,
        emulator_build_sha256: build.map(Into::into),
        core_path: core.map(|_| PathBuf::from("/cores/core.so")),
        core_sha256: core.map(Into::into),
        core_library_name: core.map(|_| "Core".into()),
        core_version: None,
    }
}

#[test]
fn only_the_same_emulator_build_and_core_is_the_same() {
    let made = retroarch(Some("aa"), Some("1.21.0"), Some("cc"));
    assert_eq!(
        compatibility(&made, &made.clone()),
        StateCompatibility::Same
    );
    // Fingerprints decide, whatever the version says.
    let renamed = retroarch(Some("AA"), Some("1.21.0-git"), Some("CC"));
    assert_eq!(compatibility(&made, &renamed), StateCompatibility::Same);
    for now in [
        retroarch(Some("bb"), Some("1.21.0"), Some("cc")),
        retroarch(None, Some("1.21.0"), Some("cc")),
        retroarch(Some("aa"), Some("1.21.0"), Some("dd")),
        retroarch(Some("aa"), Some("1.21.0"), None),
        StateOrigin {
            emulator: StateEmulator::FsUae,
            ..made.clone()
        },
    ] {
        assert!(
            matches!(compatibility(&made, &now), StateCompatibility::Unproven(_)),
            "{now:?}"
        );
    }
    // A RetroArch state with no recorded core is never proved.
    let coreless = retroarch(Some("aa"), Some("1.21.0"), None);
    assert!(matches!(
        compatibility(&coreless, &coreless.clone()),
        StateCompatibility::Unproven(_)
    ));
    // Without any fingerprint, only the same reported version counts.
    let fs_uae = |version: Option<&str>| StateOrigin {
        emulator: StateEmulator::FsUae,
        ..retroarch(None, version, None)
    };
    assert_eq!(
        compatibility(&fs_uae(Some("3.1.66")), &fs_uae(Some("3.1.66"))),
        StateCompatibility::Same
    );
    for (a, b) in [
        (Some("3.1.66"), Some("3.2.35")),
        (None, None),
        (Some("3.1.66"), None),
    ] {
        assert!(matches!(
            compatibility(&fs_uae(a), &fs_uae(b)),
            StateCompatibility::Unproven(_)
        ));
    }
}

fn state_snapshot(dir: &Path, bytes: &[u8]) -> SaveSnapshot {
    let state = dir.join("game.state");
    fs::write(&state, bytes).unwrap();
    create_snapshot(&SaveSnapshotRequest {
        location: SaveLocation {
            path: state,
            emulator: Some("RetroArch".into()),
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

#[test]
fn a_record_describes_only_the_exact_state_it_was_written_for() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = state_snapshot(dir.path(), b"state");
    let made = retroarch(Some("aa"), Some("1.21.0"), Some("cc"));
    assert_eq!(recorded_for_snapshot(&snapshot), None);
    record_for_snapshot(&snapshot, &made, 9).unwrap();
    assert_eq!(recorded_for_snapshot(&snapshot), Some(made.clone()));
    crate::save_snapshots::verify_snapshot(&snapshot).unwrap();
    assert_eq!(
        snapshot_compatibility(&snapshot, Some(&made)),
        StateCompatibility::Same
    );
    // A record for other bytes is ignored.
    let path = snapshot.storage_path.join(SNAPSHOT_RECORD);
    let mut record = load(&path).unwrap();
    record.state_sha256 = "00".repeat(32);
    save(&path, &record).unwrap();
    assert_eq!(recorded_for_snapshot(&snapshot), None);
    assert!(matches!(
        snapshot_compatibility(&snapshot, Some(&made)),
        StateCompatibility::Unproven(_)
    ));
    // A linked record is never read.
    fs::remove_file(&path).unwrap();
    let elsewhere = dir.path().join("record.json");
    record.state_sha256 = snapshot.manifest.artifacts[0].sha256.clone();
    save(&elsewhere, &record).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert_eq!(recorded_for_snapshot(&snapshot), None);
    // Nothing is left behind by a write.
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains("partial"))
        .collect();
    assert!(left.is_empty());
}

#[test]
fn a_state_goes_back_only_while_its_recorded_emulator_and_core_are_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("retroarch");
    let core = dir.path().join("core_libretro.so");
    fs::write(&exe, b"retroarch build 1").unwrap();
    fs::write(&core, b"core build 1").unwrap();
    let snapshot = state_snapshot(dir.path(), b"state");
    let made = as_installed_now(&StateOrigin {
        emulator: StateEmulator::RetroArch,
        emulator_version: Some("1.21.0".into()),
        emulator_executable: Some(exe.clone()),
        emulator_build_sha256: None,
        core_path: Some(core.clone()),
        core_sha256: None,
        core_library_name: Some("Core".into()),
        core_version: None,
    })
    .unwrap();
    assert!(made.emulator_build_sha256.is_some() && made.core_sha256.is_some());
    record_for_snapshot(&snapshot, &made, 1).unwrap();
    assert_eq!(compatibility_now(&snapshot), StateCompatibility::Same);
    // RetroArch updated in place: same version string, other bytes.
    fs::write(&exe, b"retroarch build 2").unwrap();
    assert!(matches!(
        compatibility_now(&snapshot),
        StateCompatibility::Unproven(_)
    ));
    fs::write(&exe, b"retroarch build 1").unwrap();
    fs::write(&core, b"core build 2").unwrap();
    assert!(matches!(
        compatibility_now(&snapshot),
        StateCompatibility::Unproven(_)
    ));
    // Core gone: nothing proved.
    fs::remove_file(&core).unwrap();
    assert!(matches!(
        compatibility_now(&snapshot),
        StateCompatibility::Unproven(_)
    ));
    // Nothing recorded to look at.
    let mut bare = made.clone();
    bare.emulator_executable = None;
    assert_eq!(as_installed_now(&bare), None);
}
