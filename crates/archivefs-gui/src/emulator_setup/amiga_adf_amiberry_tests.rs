//! Native Amiberry beside FS-UAE for a verified single-disk ADF, through the
//! real planner to Blue's Play action, with stand-in programs in a private
//! directory. Core's own tests prove the profile review and sandbox.
use super::*;

/// Adds a stand-in Amiberry installation with one `.uae` profile.
fn with_amiberry(lab: &mut Lab, kickstart: bool, keep_fsuae: bool) -> PathBuf {
    let base = std::fs::canonicalize(
        lab.adf
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap(),
    )
    .unwrap();
    let root = base.join("amiberry-config");
    fs::create_dir_all(root.join("configs")).unwrap();
    let rom = base.join("kick13.rom");
    if kickstart {
        fs::write(&rom, b"not a verified ROM").unwrap();
    } else {
        let _ = fs::remove_file(&rom);
    }
    fs::write(
        root.join("configs/A500.uae"),
        format!(
            "chipset_compatible=A500\nkickstart_rom_file={}\n",
            rom.display()
        ),
    )
    .unwrap();
    let exe = base.join("bin/amiberry");
    fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    if !keep_fsuae {
        lab.roots.explicit_configuration_roots.clear();
        lab.roots.explicit_executables.clear();
    }
    lab.roots
        .explicit_configuration_roots
        .push((AmigaEmulatorKind::Amiberry, root));
    lab.roots
        .explicit_executables
        .push((AmigaEmulatorKind::Amiberry, exe.clone()));
    exe
}

#[test]
fn amiberry_alone_offers_play_with_its_caveats_and_a_click_revalidates() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, false);
    let (inputs, action) = play(&lab);
    assert!(inputs.requests.is_empty());
    assert_eq!(inputs.amiberry.len(), 1);
    let GamerPlayAction::Launch(request) = action else {
        panic!("expected Play through Amiberry");
    };
    let warnings = request.unverified_warnings();
    assert!(warnings.contains(&archivefs_core::launch::AMIBERRY_ADF_DISPOSABLE_WARNING));
    assert!(warnings.contains(&archivefs_core::launch::AMIBERRY_ADF_LIMITATION));
    let TypedLaunchRequest::Standalone(StandaloneLaunchRequest::AmiberryAdf(request)) = *request
    else {
        panic!("expected the Amiberry ADF request");
    };
    assert_eq!(request.reviewed.request.selected_content, lab.adf);
    assert_eq!(
        request.reviewed.request.identity_evidence,
        identity().game_key
    );
    // The click re-derives identity from the catalogue; with none, it refuses.
    let before = fs::read(&lab.adf).unwrap();
    let refused = StandaloneLaunchRequest::AmiberryAdf(request).execute();
    assert!(
        matches!(&refused, Err(reason) if reason.contains("catalogue")),
        "{:?}",
        refused.err()
    );
    assert_eq!(fs::read(&lab.adf).unwrap(), before);
}

#[test]
fn with_fs_uae_also_ready_fs_uae_keeps_play_and_amiberry_stays_a_choice() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, true);
    let (inputs, plan, action) = plan_and_play(&lab, &[]);
    assert_eq!(inputs.requests.len(), 1);
    assert_eq!(inputs.amiberry.len(), 1);
    // An upgrade never blocks what worked: FS-UAE keeps one-click Play.
    let GamerPlayAction::Launch(request) = action else {
        panic!("FS-UAE must keep Play when Amiberry is also ready");
    };
    assert!(matches!(
        *request,
        TypedLaunchRequest::Standalone(StandaloneLaunchRequest::FsUaeAdf(_))
    ));
    // Amiberry is still listed, ready, and can be chosen explicitly.
    let amiberry = plan
        .candidates
        .iter()
        .find(|candidate| {
            matches!(
                candidate.target,
                archivefs_core::launch::LaunchTarget::Standalone {
                    adapter_id: "amiberry",
                    ..
                }
            )
        })
        .expect("Amiberry stays a candidate");
    assert_ne!(
        amiberry.readiness,
        archivefs_core::launch::LaunchReadiness::Blocked
    );
    assert_eq!(
        amiberry.preference,
        archivefs_core::launch::CandidatePreference::Undetermined
    );
    let mut chosen = plan.clone();
    chosen.game_key = Some(identity().game_key);
    assert!(archivefs_core::launch::launch_choice::is_choosable(
        &chosen, amiberry
    ));
}

#[test]
fn a_remembered_amiberry_choice_is_honoured_beside_fs_uae() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, true);
    let (inputs, _) = play(&lab);
    let (_, profile_id, _) = inputs.amiberry[0].clone();
    let remembered = [archivefs_core::launch::RememberedPreference {
        adapter_id: "amiberry".into(),
        profile_id,
    }];
    let (_, _, action) = plan_and_play(&lab, &remembered);
    let GamerPlayAction::Launch(request) = action else {
        panic!("the remembered Amiberry choice must start Amiberry");
    };
    assert!(matches!(
        *request,
        TypedLaunchRequest::Standalone(StandaloneLaunchRequest::AmiberryAdf(_))
    ));
}

#[test]
fn a_missing_kickstart_is_a_visible_firmware_blocker_not_play() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, false, false);
    let (inputs, action) = play(&lab);
    assert!(inputs.amiberry.is_empty());
    let amiberry = inputs
        .profiles
        .iter()
        .find(|p| p.adapter_id == "amiberry")
        .expect("Amiberry listed");
    assert!(amiberry.eligible);
    assert_eq!(amiberry.firmware, FirmwareReadiness::Missing);
    assert!(matches!(action, GamerPlayAction::BlockedTyped(_)));
}

#[test]
fn the_local_media_route_never_offers_amiberry() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, false);
    let media = archivefs_core::launch::local_adf_media(&lab.adf).expect("plausible floppy");
    let inputs = local_inputs_for(
        &media,
        "Amiga",
        &lab.roots,
        lab.database.clone(),
        lab.database.with_extension("toml"),
    );
    assert!(inputs.amiberry.is_empty());
    assert!(inputs.profiles.iter().all(|p| p.adapter_id != "amiberry"));
}
