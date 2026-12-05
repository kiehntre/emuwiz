use super::*;
use crate::emulator_environment::{
    HostReadOnlyFilesystem,
    retroarch::{DiscoveryEnvironment, ProfileRef, ProfileScope, discover_retroarch_environment},
};
use crate::launch::{
    CanonicalIdentityStatus, LaunchContainerKind, LaunchContentRef, ResolvedIdentity,
    RetroArchLaunchRequest, build_launch_plan, preflight_retroarch_launch,
};

struct Fixture {
    _temp: tempfile::TempDir,
    env: DiscoveryEnvironment,
    content: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for dir in ["bin", "cores", "info", "config/retroarch"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let program = root.join("bin/retroarch");
        crate::verified_game_fixture::compile_native_test_executable(&program, "exit 0\n").unwrap();
        std::fs::write(
            root.join("config/retroarch/retroarch.cfg"),
            format!(
                "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n",
                root.join("cores").display(),
                root.join("info").display()
            ),
        )
        .unwrap();
        for stem in ["mednafen_saturn", "kronos", "yabause", "yabasanshiro"] {
            std::fs::write(
                root.join(format!("cores/{stem}_libretro.so")),
                b"synthetic core",
            )
            .unwrap();
            std::fs::write(root.join(format!("info/{stem}_libretro.info")), format!(
                "display_name = \"Real metadata {stem}\"\nsystemname = \"Saturn\"\nsupported_extensions = \"cue|chd|iso\"\n")).unwrap();
        }
        let mut bytes = vec![0u8; 24 * 2048];
        bytes[..256].fill(b' ');
        bytes[..16].copy_from_slice(b"SEGA SEGASATURN ");
        bytes[16..32].copy_from_slice(b"SEGA ENTERPRISES");
        bytes[32..39].copy_from_slice(b"T-7101G");
        bytes[42..48].copy_from_slice(b"V1.004");
        bytes[48..56].copy_from_slice(b"19961117");
        bytes[56..64].copy_from_slice(b"CD-1/1  ");
        let content = root.join("test.iso");
        std::fs::write(&content, bytes).unwrap();
        let env = DiscoveryEnvironment {
            home: Some(root.as_os_str().into()),
            xdg_config_home: Some(root.join("config").into()),
            path: Some(root.join("bin").into()),
            explicit_executables: vec![program],
            user_flatpak_root: root.join("flatpak-user"),
            system_flatpak_root: root.join("flatpak-system"),
            app_image_search_roots: vec![],
            desktop_file_roots: vec![],
        };
        Self {
            _temp: temp,
            env,
            content,
        }
    }
    fn report(&self) -> RetroArchEnvironmentReport {
        discover_retroarch_environment(&HostReadOnlyFilesystem, &self.env).unwrap()
    }
    fn selection(&self) -> SaturnCoreSelection {
        let report = self.report();
        let p = &report.profiles[0];
        SaturnCoreSelection::capture(
            p,
            p.cores.iter().find(|c| c.core_stem == "yabause").unwrap(),
        )
        .unwrap()
    }
    fn plan(&self) -> LaunchPlan {
        build_launch_plan(
            &CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: "Saturn".into(),
                game_key: "T-7101G".into(),
            }),
            &LaunchContentRef {
                kind: None,
                container: Some(LaunchContainerKind::PlainFile),
                resolved_path: Some(self.content.clone()),
                requires_mount: false,
                provenance: "test".into(),
            },
            &[],
            &self.report(),
            &[],
        )
    }
    fn request(&self) -> RetroArchLaunchRequest {
        RetroArchLaunchRequest {
            launch_choice: None,
            saturn_core_selection: Some(self.selection()),
            expected_snapshot_evidence: None,
            selected_content_path: self.content.clone(),
            expected_platform_id: "Saturn".into(),
            expected_game_key: "T-7101G".into(),
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            core_stem: "yabause".into(),
            expected_appimage_executable: None,
            expected_executable_binding: None,
            expected_configuration_file: None,
        }
    }
}

#[test]
fn ambiguous_saturn_requires_selection_and_never_guesses_even_one_core() {
    let f = Fixture::new();
    let mut p = f.plan();
    assert_eq!(p.summary.blocked, 4);
    apply(&mut p, &f.report(), Ok(None));
    assert_eq!(p.summary.ready, 0);
    let s = f.selection();
    apply(&mut p, &f.report(), Ok(Some(&s)));
    assert_eq!(p.summary.ready, 1);
    assert_eq!(
        p.candidates
            .iter()
            .find(|c| c.readiness == LaunchReadiness::Ready)
            .unwrap()
            .preference,
        CandidatePreference::Remembered
    );
    let mut p = f.plan();
    p.candidates.retain(
        |c| matches!(&c.target,LaunchTarget::RetroArchCore{core_stem,..} if core_stem=="yabause"),
    );
    apply(&mut p, &f.report(), Ok(None));
    assert_eq!(p.summary.ready, 0);
}

#[test]
fn explicit_selection_survives_serialization_and_reaches_real_preflight() {
    let f = Fixture::new();
    let request = f.request();
    let saved = serde_json::to_vec(request.saturn_core_selection.as_ref().unwrap()).unwrap();
    let decoded: SaturnCoreSelection = serde_json::from_slice(&saved).unwrap();
    assert_eq!(Some(decoded), request.saturn_core_selection);
    let command = preflight_retroarch_launch(&request, &HostReadOnlyFilesystem, &f.env).unwrap();
    assert!(
        request
            .saturn_core_selection
            .as_ref()
            .unwrap()
            .matches_command(&command)
    );
    let mut unselected = request.clone();
    unselected.saturn_core_selection = None;
    assert!(preflight_retroarch_launch(&unselected, &HostReadOnlyFilesystem, &f.env).is_err());
}

#[test]
fn missing_selected_core_never_falls_back_to_the_other_three() {
    let f = Fixture::new();
    let request = f.request();
    std::fs::remove_file(&request.saturn_core_selection.as_ref().unwrap().core.path).unwrap();
    assert!(preflight_retroarch_launch(&request, &HostReadOnlyFilesystem, &f.env).is_err());
    let mut p = f.plan();
    apply(
        &mut p,
        &f.report(),
        Ok(request.saturn_core_selection.as_ref()),
    );
    assert_eq!(p.summary.ready, 0);
}

#[test]
fn changed_core_metadata_and_executable_each_require_fresh_selection() {
    for changed in ["core", "info", "executable"] {
        let f = Fixture::new();
        let request = f.request();
        let s = request.saturn_core_selection.as_ref().unwrap();
        let path = match changed {
            "core" => s.core.path.clone(),
            "info" => f._temp.path().join("info/yabause_libretro.info"),
            _ => s.executable.path.clone(),
        };
        std::fs::write(path, b"replacement bytes").unwrap();
        let discovered = discover_retroarch_environment(&HostReadOnlyFilesystem, &f.env);
        assert!(
            discovered
                .as_ref()
                .map_or(true, |report| s.validate(report).is_err()),
            "{changed}"
        );
        assert!(
            preflight_retroarch_launch(&request, &HostReadOnlyFilesystem, &f.env).is_err(),
            "{changed}"
        );
    }
}

#[test]
fn selection_preserves_firmware_and_disc_blockers() {
    let f = Fixture::new();
    let mut p = f.plan();
    let s = f.selection();
    for c in &mut p.candidates {
        c.blockers.push(LaunchBlocker::new(
            LaunchBlockerKind::RequiredFirmwareMissing,
            "BIOS missing",
        ));
        c.blockers.push(LaunchBlocker::new(
            LaunchBlockerKind::ContentNotResolved,
            "track missing",
        ));
    }
    apply(&mut p, &f.report(), Ok(Some(&s)));
    assert_eq!(p.summary.ready, 0);
    assert!(p.candidates.iter().all(|c| {
        c.blockers
            .iter()
            .any(|b| b.kind == LaunchBlockerKind::RequiredFirmwareMissing)
    }));
    assert!(p.candidates.iter().all(|c| {
        c.blockers
            .iter()
            .any(|b| b.kind == LaunchBlockerKind::ContentNotResolved)
    }));
}

#[test]
fn spawn_rejects_backend_replaced_after_preflight() {
    let f = Fixture::new();
    let command =
        preflight_retroarch_launch(&f.request(), &HostReadOnlyFilesystem, &f.env).unwrap();
    let core = command.selection.core_library.clone();
    let result = super::super::execution::spawn_retroarch_guarded(command, || {
        std::fs::write(core, b"changed after preflight").unwrap();
        Ok(())
    });
    assert!(result.is_err());
}

#[test]
fn same_size_rewrites_with_restored_mtime_are_still_refused() {
    for executable in [false, true] {
        let f = Fixture::new();
        let request = f.request();
        let selection = request.saturn_core_selection.as_ref().unwrap();
        let binding = if executable {
            &selection.executable
        } else {
            &selection.core
        };
        let mut bytes = std::fs::read(&binding.path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(&binding.path, bytes).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&binding.path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(binding.modified.unwrap()))
            .unwrap();
        let now = FileBinding::capture(&binding.path).unwrap();
        assert_eq!(now.size, binding.size);
        assert_eq!(now.modified, binding.modified);
        assert!(selection.validate(&f.report()).is_err());
        assert!(preflight_retroarch_launch(&request, &HostReadOnlyFilesystem, &f.env).is_err());
    }
}

#[test]
fn explicit_native_choice_resolves_same_core_in_unsupported_flatpak_profile() {
    let f = Fixture::new();
    let selection = f.selection();
    let mut report = f.report();
    report
        .profiles
        .retain(|p| p.profile_kind == ProfileKind::Native);
    report.profiles[0]
        .cores
        .retain(|c| c.core_stem == "yabause");
    let mut flatpak = report.profiles[0].clone();
    flatpak.profile_kind = ProfileKind::Flatpak;
    // An installed Flatpak: an uninstalled scope offers no candidate.
    flatpak.evidence.flatpak_metadata_found = true;
    report.profiles.push(flatpak);
    let content = f.plan().candidates[0].content.clone();
    let mut plan = build_launch_plan(
        &CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "Saturn".into(),
            game_key: "T-7101G".into(),
        }),
        &content,
        &[],
        &report,
        &[],
    );
    assert!(plan.candidates.iter().any(|c| !c.warnings.is_empty()));
    apply(&mut plan, &report, Ok(Some(&selection)));
    assert_eq!(plan.summary.ready, 1);
    assert_eq!(plan.summary.blocked, 1);
    assert!(plan.candidates.iter().all(|c| {
        c.blockers
            .iter()
            .all(|b| b.kind != LaunchBlockerKind::AmbiguousCore)
            && c.warnings.iter().all(|w| {
                w.kind != super::super::readiness::LaunchWarningKind::MultipleEligibleProfiles
            })
    }));
    assert!(plan.candidates[0].warnings.is_empty());
}

// --- Flatpak RetroArch: its own Saturn cores, chosen explicitly -----------

const FLATPAK_DATA: &str = ".var/app/org.libretro.RetroArch";

impl Fixture {
    /// An installed user-scope Flatpak RetroArch with its own `cores` and the
    /// settings RetroArch 1.22.2 writes on first run: core information inside
    /// the application (`/app/share/libretro/info`), which on the host is the
    /// installed application's own files.
    fn with_flatpak(mut self, cores: &[&str]) -> Self {
        // A chosen program leaves only its own installation, so both
        // installations are found the way a user with no choice saved sees
        // them: the native program from `PATH`, the Flatpak from its metadata.
        self.env.explicit_executables.clear();
        let root = self._temp.path();
        crate::verified_game_fixture::compile_native_test_executable(
            &root.join("bin/flatpak"),
            "exit 0\n",
        )
        .unwrap();
        let app = root.join("flatpak-user/app/org.libretro.RetroArch");
        let info = app.join("current/active/files/share/libretro/info");
        std::fs::create_dir_all(&info).unwrap();
        let config = root.join(FLATPAK_DATA).join("config/retroarch");
        std::fs::create_dir_all(config.join("cores")).unwrap();
        std::fs::write(
            config.join("retroarch.cfg"),
            "libretro_directory = \"~/.var/app/org.libretro.RetroArch/config/retroarch/cores\"\n\
             libretro_info_path = \"/app/share/libretro/info\"\n\
             overlay_directory = \"/app/share/libretro/overlays\"\n",
        )
        .unwrap();
        for stem in ["mednafen_saturn", "kronos", "yabause", "yabasanshiro"] {
            std::fs::write(info.join(format!("{stem}_libretro.info")), format!(
                "display_name = \"Flatpak metadata {stem}\"\nsystemname = \"Saturn\"\nsupported_extensions = \"cue|chd|iso\"\n")).unwrap();
        }
        for stem in cores {
            std::fs::write(
                config.join(format!("cores/{stem}_libretro.so")),
                b"synthetic flatpak core",
            )
            .unwrap();
        }
        self
    }
    fn flatpak_profile(report: &RetroArchEnvironmentReport) -> &RetroArchProfile {
        report
            .profiles
            .iter()
            .find(|p| p.profile_kind == ProfileKind::Flatpak && p.scope == ProfileScope::User)
            .unwrap()
    }
    fn flatpak_selection(&self, stem: &str) -> Result<SaturnCoreSelection, String> {
        let report = self.report();
        let p = Self::flatpak_profile(&report);
        let core = p
            .cores
            .iter()
            .find(|c| c.core_stem == stem)
            .ok_or("no such Flatpak core")?;
        SaturnCoreSelection::capture(p, core)
    }
    fn flatpak_request(&self, stem: &str) -> RetroArchLaunchRequest {
        let mut request = self.request();
        request.profile = ProfileRef {
            profile_kind: ProfileKind::Flatpak,
            scope: ProfileScope::User,
        };
        request.core_stem = stem.into();
        request.saturn_core_selection = Some(self.flatpak_selection(stem).unwrap());
        request
    }
}

fn plain_play(
    request: &RetroArchLaunchRequest,
    env: &DiscoveryEnvironment,
) -> Result<crate::launch::RetroArchCommand, crate::launch::LaunchPreflightError> {
    crate::launch::execution::preflight_retroarch_launch_with_playlist(
        request,
        &HostReadOnlyFilesystem,
        env,
        None,
    )
}

#[test]
fn flatpak_saturn_cores_are_found_from_the_installed_application_core_information() {
    let f = Fixture::new().with_flatpak(&["kronos", "yabause"]);
    let report = f.report();
    let p = Fixture::flatpak_profile(&report);
    let saturn: Vec<&str> = p
        .cores
        .iter()
        .filter(|c| crate::launch::platform_map::retroarch_platform_matches(&c.info, "Saturn"))
        .map(|c| c.core_stem.as_str())
        .collect();
    // Only the cores the Flatpak actually has, not every core it has
    // information for, and not the native RetroArch's.
    assert_eq!(saturn, vec!["kronos", "yabause"]);
}

#[test]
fn an_existing_flatpak_saturn_core_choice_reaches_the_flatpak_run_command() {
    let f = Fixture::new().with_flatpak(&["kronos", "yabause"]);
    let request = f.flatpak_request("kronos");
    let selection = request.saturn_core_selection.clone().unwrap();
    assert_eq!(selection.profile(), request.profile);
    // A Flatpak choice survives saving; a native one keeps its old form.
    let saved = serde_json::to_string(&selection).unwrap();
    assert!(saved.contains("\"flatpak\":\"user\""), "{saved}");
    assert_eq!(
        serde_json::from_str::<SaturnCoreSelection>(&saved).unwrap(),
        selection
    );
    assert!(
        !serde_json::to_string(&f.selection())
            .unwrap()
            .contains("flatpak")
    );

    let mut plan = f.plan();
    apply(&mut plan, &f.report(), Ok(Some(&selection)));
    assert_eq!(plan.summary.ready, 1, "exactly the chosen Flatpak core");
    assert!(matches!(&plan.candidates[0].target,
        LaunchTarget::RetroArchCore { profile, core_stem, .. }
            if *profile == request.profile && core_stem == "kronos"));

    let command = plain_play(&request, &f.env).expect("Flatpak Saturn plain Play");
    let root = f._temp.path();
    let core = root
        .join(FLATPAK_DATA)
        .join("config/retroarch/cores/kronos_libretro.so");
    let mut game_folder = std::ffi::OsString::from("--filesystem=");
    game_folder.push(root);
    game_folder.push(":ro");
    assert_eq!(command.executable, root.join("bin/flatpak"));
    assert_eq!(
        command.arguments,
        vec![
            "run".into(),
            game_folder,
            "org.libretro.RetroArch".into(),
            "-L".into(),
            core.into_os_string(),
            f.content.clone().into_os_string(),
        ]
    );
    assert!(selection.matches_command(&command));
    assert_eq!(command.saturn_core_selection, Some(selection));

    // Native behaviour is unchanged: a native choice still runs native.
    let native = preflight_retroarch_launch(&f.request(), &HostReadOnlyFilesystem, &f.env).unwrap();
    assert_eq!(native.executable, root.join("bin/retroarch"));
    assert_eq!(native.selection.profile.profile_kind, ProfileKind::Native);
}

#[test]
fn a_missing_flatpak_saturn_core_is_named_with_how_to_install_it_and_never_replaced() {
    let f = Fixture::new().with_flatpak(&["kronos", "yabause"]);
    let request = f.flatpak_request("yabause");
    let selection = request.saturn_core_selection.clone().unwrap();
    std::fs::remove_file(
        f._temp
            .path()
            .join(FLATPAK_DATA)
            .join("config/retroarch/cores/yabause_libretro.so"),
    )
    .unwrap();
    let report = f.report();
    let error = selection.validate(&report).unwrap_err();
    assert!(
        error.contains("yabause")
            && error.contains("not installed in the Flatpak RetroArch")
            && error.contains("Online Updater")
            && error.contains("never switches"),
        "{error}"
    );
    // Kronos is still installed in the same Flatpak, and is not used.
    let mut plan = f.plan();
    apply(&mut plan, &report, Ok(Some(&selection)));
    assert_eq!(plan.summary.ready, 0);
    assert!(
        plan.candidates
            .iter()
            .all(|c| c.blockers.iter().any(|b| b.detail == error))
    );
    let refused = plain_play(&request, &f.env).unwrap_err();
    assert!(
        refused
            .detail
            .contains("not installed in the Flatpak RetroArch"),
        "{}",
        refused.detail
    );

    // A core that was never there cannot be chosen at all.
    assert!(f.flatpak_selection("mednafen_saturn").is_err());
}

#[test]
fn a_flatpak_core_outside_its_own_folder_cannot_be_chosen() {
    let f = Fixture::new().with_flatpak(&["kronos"]);
    let report = f.report();
    let mut p = Fixture::flatpak_profile(&report).clone();
    let mut core = p.cores[0].clone();
    core.full_path = crate::emulator_environment::EncodedPath::from_path(
        &f._temp.path().join("cores/kronos_libretro.so"),
    );
    p.cores = vec![core.clone()];
    let error = SaturnCoreSelection::capture(&p, &core).unwrap_err();
    assert!(
        error.contains("outside the Flatpak RetroArch's own folder"),
        "{error}"
    );
}
