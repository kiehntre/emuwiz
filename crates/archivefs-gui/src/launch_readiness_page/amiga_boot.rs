//! Project the existing FS-UAE boot planner's refusal into both Blue entry points.
use super::*;

pub(crate) fn apply(plan: &mut LaunchPlan, context: &AmigaWHDLoadLaunchContext) {
    for candidate in &mut plan.candidates {
        let LaunchTarget::Standalone {
            adapter_id: "fsuae",
            profile_id,
            ..
        } = &candidate.target
        else {
            continue;
        };
        // FS-UAE for a zipped IPF set needs its own CAPSImg plugin; a
        // missing one is the existing "set up the emulator" step.
        if let Some((_, _, request)) = context
            .ipf_zip
            .iter()
            .find(|(adapter, profile, _)| adapter == "fsuae" && profile == profile_id)
        {
            // The planner has no runnable path for a ZIP; this route takes
            // the disks out itself at Play, after re-checking the content
            // key from the opened file.
            candidate.blockers.retain(|b| {
                b.kind != archivefs_core::launch::LaunchBlockerKind::ContentNotResolved
            });
            if candidate.blockers.is_empty() {
                candidate.readiness = if candidate.warnings.is_empty() {
                    LaunchReadiness::Ready
                } else {
                    LaunchReadiness::ReadyWithWarnings
                };
            }
            if let Err(detail) =
                archivefs_core::launch::amiga_caps_plugin::require_fsuae_caps_plugin(
                    &request.plugins_dir,
                )
            {
                candidate
                    .blockers
                    .push(archivefs_core::launch::LaunchBlocker::new(
                        archivefs_core::launch::LaunchBlockerKind::FsUaeIpfBackendUnavailable,
                        detail,
                    ));
                candidate.readiness = LaunchReadiness::Blocked;
            }
            continue;
        }
        let Some((_, _, request)) = context
            .requests
            .iter()
            .find(|(adapter, profile, _)| adapter == "fsuae" && profile == profile_id)
        else {
            continue;
        };
        let boot = saved_plan(request);
        if !boot.blockers.is_empty() {
            candidate.blockers.extend(boot.blockers);
            candidate.readiness = LaunchReadiness::Blocked;
        }
    }
    plan.summary.ready = plan
        .candidates
        .iter()
        .filter(|c| c.readiness == LaunchReadiness::Ready)
        .count();
    plan.summary.ready_with_warnings = plan
        .candidates
        .iter()
        .filter(|c| c.readiness == LaunchReadiness::ReadyWithWarnings)
        .count();
    plan.summary.blocked = plan
        .candidates
        .iter()
        .filter(|c| c.readiness == LaunchReadiness::Blocked)
        .count();
}

pub(super) fn saved_plan(
    request: &WHDLoadLaunchInput,
) -> archivefs_core::launch::AmigaWHDLoadCommandPlan {
    #[cfg(target_os = "linux")]
    {
        archivefs_core::launch::plan_fsuae_boot_with_saved_trainers(request)
    }
    #[cfg(not(target_os = "linux"))]
    {
        archivefs_core::launch::build_fsuae_whdload_command_plan(request)
    }
}

pub(super) fn show_configuration(
    ui: &mut egui::Ui,
    candidate: &LaunchCandidate,
    context: &AmigaWHDLoadLaunchContext,
) {
    let LaunchTarget::Standalone {
        adapter_id: "fsuae",
        profile_id,
        ..
    } = &candidate.target
    else {
        return;
    };
    let Some((_, _, request)) = context
        .requests
        .iter()
        .find(|(adapter, profile, _)| adapter == "fsuae" && profile == profile_id)
    else {
        return;
    };
    ui.collapsing("WHDLoad saved options and effective launch", |ui| {
        let plan = saved_plan(request);
        if let Some(command) = plan.command {
            ui.label(format!("Selected CUSTOM values: {}", command.trainer.as_ref().map(|t| t.arguments.join(" ")).unwrap_or_else(|| "none".into())));
            ui.label(format!("Verified package: {} · slave: {}", command.target.display(), command.selected_slave));
            ui.label(command.preview);
            ui.small("Generated isolated configuration: template firmware; System read-only; disposable Games writable; no live profile mounts. Source package and emulator settings are preserved. New session saves are discarded.");
        } else {
            for blocker in plan.blockers { ui.label(blocker.detail); }
            ui.label("Saved options have not been handed to a game. Gameplay NOT CONFIRMED.");
        }
    });
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use archivefs_core::launch::{
        CandidatePreference, FirmwareReadiness, LaunchContentRef, LaunchPlanSummary,
    };

    #[test]
    fn missing_boot_template_blocks_panel_and_game_details_without_changing_adf() {
        let request = super::super::amiga_retry_tests::request();
        let context = AmigaWHDLoadLaunchContext {
            requests: vec![("fsuae".into(), request.profile.profile_id.clone(), request)],
            adf: vec![],
            ipf_zip: vec![],
            #[cfg(target_os = "linux")]
            amiberry_adf: Vec::new(),
        };
        let candidate = LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "fsuae",
                profile_id: "synthetic".into(),
                profile_path: None,
            },
            content: LaunchContentRef {
                kind: None,
                container: None,
                resolved_path: Some("/disposable/game.lha".into()),
                requires_mount: false,
                provenance: "synthetic".into(),
            },
            firmware: FirmwareReadiness::NotRequired,
            blockers: vec![],
            warnings: vec![],
            readiness: LaunchReadiness::Ready,
            preference: CandidatePreference::SoleEligible,
        };
        let mut adf = candidate.clone();
        if let LaunchTarget::Standalone { profile_id, .. } = &mut adf.target {
            *profile_id = "adf-only".into();
        }
        let mut plan = LaunchPlan {
            platform_id: Some("Amiga".into()),
            game_key: Some("synthetic".into()),
            candidates: vec![candidate, adf.clone()],
            summary: LaunchPlanSummary::default(),
            media_topology: None,
        };
        apply(&mut plan, &context);
        assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
        assert!(
            plan.candidates[0]
                .blockers
                .iter()
                .any(|b| b.detail.contains("synthetic missing boot template"))
        );
        // Both Game Details and the Launch panel select through this shared
        // typed request gate; a missing template cannot expose a Play request.
        assert!(
            typed_launch_request(
                &plan,
                &plan.candidates[0],
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(&context),
            )
            .is_none()
        );
        assert_eq!(plan.candidates[1], adf);
        assert_eq!(plan.summary.ready, 1);
        assert_eq!(plan.summary.blocked, 1);
    }
}
