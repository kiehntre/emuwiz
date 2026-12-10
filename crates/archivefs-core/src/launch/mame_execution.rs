//! Native MAME execution with live executable/set-verdict preflight.
//!
//! This module only starts MAME with a minimal native argv. It does not claim
//! that a successful spawn means the game booted, and it never mounts,
//! extracts, rebuilds, or repacks ROM content.

use std::fs;
use std::path::PathBuf;

use crate::dat::set::SetResolution;
use crate::launch::mame_command::{MameCommand, build_mame_command_plan_with_extra};
use crate::launch::planning::CanonicalIdentityStatus;
use crate::launch::process_spawn::{
    CapturedFileIdentity, PreparedProcessCommand, WatchedProcess, spawn_watched_process,
};
use crate::launch::readiness::LaunchBlocker;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MameLaunchRequest {
    pub identity: CanonicalIdentityStatus,
    pub set_resolutions: Vec<SetResolution>,
    pub expected_executable: PathBuf,
    /// Exact archive/ROM content selected by the user. MAME usually receives
    /// the machine shortname instead of this path in argv.
    pub selected_content: PathBuf,
    /// Optional point-in-time identity captured with the selection. When
    /// present, preflight rejects a replacement at the same path.
    pub expected_content_identity: Option<CapturedFileIdentity>,
    /// Exact collection root supplied to MAME with `-rompath`. It is derived
    /// from the trusted logical-set path, never from a product hard-code.
    pub rom_search_path: PathBuf,
    /// Additional read-only ROM search paths (default empty), passed after
    /// `rom_search_path`. Re-validated at preflight; never written to.
    pub extra_rompaths: Vec<PathBuf>,
    /// The MAME BIOS settings the Arcade verdict depends on (default-BIOS
    /// exemption). Preflight refuses the launch if they changed since.
    pub default_bios_evidence: Option<crate::arcade_mame_routing::BiosSettingsEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MameLaunchPreflightError {
    pub blockers: Vec<LaunchBlocker>,
}

#[derive(Debug)]
pub enum MameLaunchExecutionError {
    Preflight(MameLaunchPreflightError),
    Spawn(std::io::Error),
}

/// Revalidates the exact executable and current set evidence immediately
/// before producing the command. The caller supplies fresh set resolutions;
/// cached absence is never treated as a pass.
pub fn preflight_mame_launch(
    request: &MameLaunchRequest,
) -> Result<MameCommand, MameLaunchPreflightError> {
    if request
        .default_bios_evidence
        .as_ref()
        .is_some_and(|evidence| !evidence.is_current())
    {
        return Err(MameLaunchPreflightError {
            blockers: vec![LaunchBlocker::new(
                crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable,
                "MAME's BIOS settings changed after this set was checked; it is being checked again",
            )],
        });
    }
    let executable = &request.expected_executable;
    let metadata = fs::symlink_metadata(executable).map_err(|_| MameLaunchPreflightError {
        blockers: vec![LaunchBlocker::new(
            crate::launch::readiness::LaunchBlockerKind::MameEmulatorUnavailable,
            "the authorized MAME executable is no longer available",
        )],
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(MameLaunchPreflightError {
            blockers: vec![LaunchBlocker::new(
                crate::launch::readiness::LaunchBlockerKind::MameEmulatorUnavailable,
                "the authorized MAME executable is not a regular file",
            )],
        });
    }
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 == 0 {
        return Err(MameLaunchPreflightError {
            blockers: vec![LaunchBlocker::new(
                crate::launch::readiness::LaunchBlockerKind::MameEmulatorUnavailable,
                "the authorized MAME executable is not executable",
            )],
        });
    }
    // A set reached through a library link (the archive itself, or a linked
    // folder above it) is taken through the shared link gate, which names
    // the cause when the link cannot be used. MAME still finds the set by
    // its short name in the collection folder; the folder of the real file
    // is added below as a read-only ROM path for parents and BIOS sets.
    let content = crate::launch::linked_content::resolve_launch_content(&request.selected_content)
        .map_err(|detail| MameLaunchPreflightError {
            blockers: vec![LaunchBlocker::new(
                crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable,
                detail,
            )],
        })?;
    let linked_rompath = if let Some(bound) = content.bound {
        if let Some(expected) = request.expected_content_identity
            && (!fs::metadata(&content.real).is_ok_and(|metadata| metadata.is_file())
                || bound != expected)
        {
            return Err(MameLaunchPreflightError {
                blockers: vec![LaunchBlocker::new(
                    crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable,
                    "the selected MAME archive/content changed since it was authorized",
                )],
            });
        }
        crate::launch::linked_media::linked_rompath(&request.selected_content)
    } else {
        let content_metadata = fs::symlink_metadata(&request.selected_content).map_err(|_| {
            MameLaunchPreflightError {
                blockers: vec![LaunchBlocker::new(
                    crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable,
                    "the selected MAME archive/content is no longer available",
                )],
            }
        })?;
        if content_metadata.file_type().is_symlink()
            || (!content_metadata.is_file() && !content_metadata.is_dir())
        {
            return Err(MameLaunchPreflightError {
                blockers: vec![LaunchBlocker::new(
                    crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable,
                    "the selected MAME archive/content is not a regular file or directory",
                )],
            });
        }
        if let Some(expected) = request.expected_content_identity
            && (!content_metadata.is_file()
                || CapturedFileIdentity::capture(&content_metadata) != expected)
        {
            return Err(MameLaunchPreflightError {
                blockers: vec![LaunchBlocker::new(
                    crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable,
                    "the selected MAME archive/content changed since it was authorized",
                )],
            });
        }
        None
    };
    let search_path_metadata =
        fs::symlink_metadata(&request.rom_search_path).map_err(|_| MameLaunchPreflightError {
            blockers: vec![LaunchBlocker::new(
                crate::launch::readiness::LaunchBlockerKind::MameSearchPathUnconfigured,
                "the configured MAME ROM/search path is no longer available",
            )],
        })?;
    // Only for a linked set that the shared gate has just accepted: its own
    // collection folder may be the library link that was followed to reach
    // it. Any other search path stays strict.
    let followed_library_folder = content.linked()
        && request.selected_content.parent() == Some(request.rom_search_path.as_path())
        && fs::metadata(&request.rom_search_path).is_ok_and(|metadata| metadata.is_dir());
    if !followed_library_folder
        && (search_path_metadata.file_type().is_symlink() || !search_path_metadata.is_dir())
    {
        return Err(MameLaunchPreflightError {
            blockers: vec![LaunchBlocker::new(
                crate::launch::readiness::LaunchBlockerKind::MameSearchPathUnconfigured,
                "the configured MAME ROM/search path is not a safe directory",
            )],
        });
    }
    let Some(resolution) = request.set_resolutions.first() else {
        return Err(MameLaunchPreflightError {
            blockers: vec![LaunchBlocker::new(
                crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable,
                "no current DAT-backed MAME set verdict is available",
            )],
        });
    };
    if request.set_resolutions.len() == 1 && resolution.archive_path != request.selected_content {
        return Err(MameLaunchPreflightError {
            blockers: vec![LaunchBlocker::new(
                crate::launch::readiness::LaunchBlockerKind::MameSetIdentityUnavailable,
                "selected MAME content no longer matches the authorized set evidence",
            )],
        });
    }
    let mut extra_rompaths = request.extra_rompaths.clone();
    if let Some(folder) = linked_rompath
        && folder != request.rom_search_path
        && !extra_rompaths.contains(&folder)
    {
        extra_rompaths.push(folder);
    }
    let plan = build_mame_command_plan_with_extra(
        &request.identity,
        &request.set_resolutions,
        Some(executable),
        Some(&request.rom_search_path),
        &extra_rompaths,
    );
    match (plan.command, plan.blockers.is_empty()) {
        (Some(command), true) => Ok(command),
        (_, _) => Err(MameLaunchPreflightError {
            blockers: plan.blockers,
        }),
    }
}

pub fn spawn_mame(command: &MameCommand) -> std::io::Result<WatchedProcess> {
    spawn_watched_process(&PreparedProcessCommand {
        executable: command.executable.clone(),
        arguments: command.arguments.clone(),
        working_directory: command.working_directory.clone(),
    })
}

pub fn preflight_and_launch_mame(
    request: &MameLaunchRequest,
) -> Result<WatchedProcess, MameLaunchExecutionError> {
    let mut command =
        preflight_mame_launch(request).map_err(MameLaunchExecutionError::Preflight)?;
    add_picture_style(&mut command, request);
    spawn_mame(&command).map_err(MameLaunchExecutionError::Spawn)
}

/// APOLLO: adds the picture style remembered for this game (else for its
/// system) as launch-only MAME options, after every check and only when the
/// game is really being started. Nothing is written anywhere. Never blocks
/// Play: anything missing leaves MAME on the person's own settings.
pub(crate) fn add_picture_style(command: &mut MameCommand, request: &MameLaunchRequest) {
    add_picture_style_from(command, request, None);
}

/// The one launch-stage helper behind both the plain and the cheat launch.
/// `store` is a test seam; `None` is EmuWiz's own saved choices (and does
/// nothing in unit tests, so they never read the real profile).
pub(crate) fn add_picture_style_from(
    command: &mut MameCommand,
    request: &MameLaunchRequest,
    store: Option<&std::path::Path>,
) {
    if store.is_none() && cfg!(test) {
        return;
    }
    let CanonicalIdentityStatus::Resolved(identity) = &request.identity else {
        return;
    };
    match store {
        Some(store) => {
            crate::apollo::mame::apply_remembered_mame_style(
                store,
                &identity.platform_id,
                &identity.game_key,
                &command.executable,
                &mut command.arguments,
            );
        }
        None => {
            crate::apollo::mame::apply_saved_mame_style(
                &identity.platform_id,
                &identity.game_key,
                &command.executable,
                &mut command.arguments,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::dependency::{DependencyState, SetDependencyReport};
    use crate::dat::set::{SetIdentity, SetResolution, SetState};
    use crate::launch::planning::{CanonicalIdentityStatus, ResolvedIdentity};
    use std::os::unix::fs::PermissionsExt;

    fn request(executable: PathBuf) -> MameLaunchRequest {
        let selected_content = executable.with_extension("zip");
        std::fs::write(&selected_content, b"verified set placeholder").unwrap();
        let expected_content_identity = Some(CapturedFileIdentity::capture(
            &std::fs::symlink_metadata(&selected_content).unwrap(),
        ));
        let rom_search_path = selected_content.parent().unwrap().to_path_buf();
        MameLaunchRequest {
            identity: CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: "Arcade".into(),
                game_key: "test;set".into(),
            }),
            set_resolutions: vec![SetResolution {
                identity: SetIdentity {
                    source_id: "mame".into(),
                    game_name: "test;set".into(),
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
            }],
            expected_executable: executable,
            selected_content,
            expected_content_identity,
            rom_search_path,
            extra_rompaths: Vec::new(),
            default_bios_evidence: None,
        }
    }

    #[test]
    fn fake_executable_receives_exact_set_argument_and_reports_exit() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("fake-mame");
        std::fs::write(
            &executable,
            "#!/bin/sh\nprintf '%s' \"$3\" > \"$0.argv\"\nexit 7\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let request = request(executable.clone());
        let command = preflight_mame_launch(&request).unwrap();
        assert_eq!(command.arguments[0], std::ffi::OsString::from("-rompath"));
        assert_eq!(command.arguments[1], request.rom_search_path.as_os_str());
        assert_eq!(command.arguments[2], std::ffi::OsString::from("test;set"));
        let mut process = spawn_mame(&command).unwrap();
        while process.poll().is_none() {
            std::thread::yield_now();
        }
        assert_eq!(
            process.poll().unwrap().status.as_ref().unwrap().code(),
            Some(7)
        );
        assert_eq!(
            std::fs::read_to_string(executable.with_extension("argv")).unwrap(),
            "test;set"
        );
    }

    #[test]
    fn a_library_link_to_the_set_launches_with_its_real_folder_and_a_broken_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (store, library) = (root.join("store"), root.join("library"));
        std::fs::create_dir(&store).unwrap();
        std::fs::create_dir(&library).unwrap();
        let executable = store.join("fake-mame");
        std::fs::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut request = request(executable);
        let real = request.selected_content.clone();
        let link = library.join("fake-mame.zip");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let before = std::fs::read(&real).unwrap();
        request.selected_content = link.clone();
        request.set_resolutions[0].archive_path = link.clone();
        request.rom_search_path = library.clone();
        request.expected_content_identity = Some(
            crate::launch::linked_content::linked_file_identity(&link)
                .expect("the row is a link")
                .expect("the link is usable"),
        );
        // MAME is given the set's short name, the library folder holding the
        // link, and the real file's folder as a read-only ROM path.
        let command = preflight_mame_launch(&request).unwrap();
        assert_eq!(command.arguments[0], std::ffi::OsString::from("-rompath"));
        assert_eq!(
            command.arguments[1],
            crate::arcade_mame_routing::rompath_argument(&library, std::slice::from_ref(&store))
        );
        assert_eq!(command.arguments[2], std::ffi::OsString::from("test;set"));
        assert_eq!(std::fs::read(&real).unwrap(), before);
        // The link leads nowhere: refused with the cause.
        std::fs::remove_file(&real).unwrap();
        let error = preflight_mame_launch(&request).unwrap_err();
        assert!(
            error.blockers.iter().any(|blocker| {
                blocker.kind
                    == crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable
                    && blocker.detail.contains("not there")
            }),
            "{:?}",
            error.blockers
        );
    }

    #[test]
    fn missing_selected_content_is_blocked_before_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("fake-mame");
        std::fs::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut request = request(executable);
        request.selected_content = dir.path().join("gone.zip");
        let error = preflight_mame_launch(&request).unwrap_err();
        assert!(error.blockers.iter().any(|blocker| {
            blocker.kind == crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable
        }));
    }

    #[test]
    fn selected_content_drift_is_blocked_without_changing_machine_target() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("fake-mame");
        std::fs::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut request = request(executable);
        request.selected_content = dir.path().join("different.zip");
        request.expected_content_identity = None;
        std::fs::write(&request.selected_content, b"different").unwrap();
        let error = preflight_mame_launch(&request).unwrap_err();
        assert!(error.blockers.iter().any(|blocker| {
            blocker.kind == crate::launch::readiness::LaunchBlockerKind::MameSetIdentityUnavailable
        }));
    }

    #[test]
    fn selected_content_replacement_at_the_same_path_is_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("fake-mame");
        std::fs::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let request = request(executable);
        std::fs::write(
            &request.selected_content,
            b"replacement with a different size",
        )
        .unwrap();
        let error = preflight_mame_launch(&request).unwrap_err();
        assert!(error.blockers.iter().any(|blocker| {
            blocker.kind == crate::launch::readiness::LaunchBlockerKind::MameSetVerdictUnavailable
        }));
    }
}
