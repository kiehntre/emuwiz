use super::*;
use crate::dat::dependency::{DependencyState, SetDependencyReport};
use crate::dat::model::DatEcosystem;
use crate::dat::set::{SetIdentity, SetResolution, SetState};
use crate::launch::fbneo_command::FbneoIdentityEvidence;
use crate::launch::planning::{CanonicalIdentityStatus, ResolvedIdentity};
use std::os::unix::fs::PermissionsExt;

fn request(executable: PathBuf) -> FbneoLaunchRequest {
    let selected_content = executable.with_extension("zip");
    std::fs::write(&selected_content, b"verified").unwrap();
    let expected =
        CapturedFileIdentity::capture(&std::fs::symlink_metadata(&selected_content).unwrap());
    FbneoLaunchRequest {
        identity: CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "Arcade".into(),
            game_key: "sf2".into(),
        }),
        set: FbneoSetEvidence {
            driver_name: "sf2".into(),
            resolution: SetResolution {
                identity: SetIdentity {
                    source_id: "fbneo".into(),
                    game_name: "sf2".into(),
                },
                archive_path: selected_content.clone(),
                state: SetState::Complete,
                members_required: Vec::new(),
                members_verified: Vec::new(),
                members_bad: Vec::new(),
                members_optional: Vec::new(),
                members_borrowed: Vec::new(),
                disks_required: Vec::new(),
                disks_identity_matched: Vec::new(),
                disks_parent_required: Vec::new(),
                dependencies: SetDependencyReport {
                    state: DependencyState::NotApplicable,
                    requirements: Vec::new(),
                },
            },
            identity_evidence: FbneoIdentityEvidence::VerifiedDat {
                source_id: "fbneo".into(),
                ecosystem: DatEcosystem::FBNeo,
            },
        },
        expected_executable: executable,
        selected_content,
        expected_content_identity: Some(expected),
    }
}

#[test]
fn preflight_and_spawn_preserve_driver_and_paths_with_spaces() {
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("FinalBurn Neo");
    std::fs::write(
        &executable,
        b"#!/bin/sh\nprintf '%s' \"$1\" > \"$0.argv\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let request = request(executable.clone());
    let command = preflight_fbneo_launch(&request).unwrap();
    assert_eq!(command.arguments, vec![std::ffi::OsString::from("sf2")]);
    let mut process = spawn_fbneo(&command).unwrap();
    while process.poll().is_none() {
        std::thread::yield_now();
    }
    assert_eq!(
        std::fs::read_to_string(executable.with_extension("argv")).unwrap(),
        "sf2"
    );
}

#[test]
fn replaced_content_at_the_same_path_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("fbneo");
    std::fs::write(&executable, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let request = request(executable);
    std::fs::write(&request.selected_content, b"replacement with another size").unwrap();
    let error = preflight_fbneo_launch(&request).unwrap_err();
    assert!(
        error
            .blockers
            .iter()
            .any(|b| b.kind == LaunchBlockerKind::FbneoContentUnavailable)
    );
}

#[test]
fn selected_content_path_drift_and_symlinks_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("fbneo");
    std::fs::write(&executable, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut request = request(executable);
    request.selected_content = dir.path().join("other.zip");
    std::fs::write(&request.selected_content, b"other").unwrap();
    let error = preflight_fbneo_launch(&request).unwrap_err();
    assert!(
        error
            .blockers
            .iter()
            .any(|b| b.kind == LaunchBlockerKind::FbneoContentUnavailable)
    );
}

#[test]
fn a_library_link_to_the_set_launches_and_a_broken_one_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let executable = root.join("fbneo");
    std::fs::write(&executable, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut request = request(executable);
    let real = request.selected_content.clone();
    std::fs::create_dir(root.join("library")).unwrap();
    let link = root.join("library/sf2.zip");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let before = std::fs::read(&real).unwrap();
    request.selected_content = link.clone();
    request.set.resolution.archive_path = link.clone();
    request.expected_content_identity = Some(
        crate::launch::linked_content::linked_file_identity(&link)
            .expect("the row is a link")
            .expect("the link is usable"),
    );
    // FBNeo is given the driver name; the set it was checked as is the row.
    let command = preflight_fbneo_launch(&request).unwrap();
    assert_eq!(command.arguments, vec![std::ffi::OsString::from("sf2")]);
    assert_eq!(command.selected_content, link);
    assert_eq!(std::fs::read(&real).unwrap(), before);
    // The link leads nowhere: refused with the cause.
    std::fs::remove_file(&real).unwrap();
    let error = preflight_fbneo_launch(&request).unwrap_err();
    assert!(
        error.blockers.iter().any(|blocker| {
            blocker.kind == LaunchBlockerKind::FbneoContentUnavailable
                && blocker.detail.contains("not there")
        }),
        "{:?}",
        error.blockers
    );
}
