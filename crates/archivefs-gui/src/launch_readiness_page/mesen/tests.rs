use super::*;
use crate::emulator_setup::mesen::tests::{
    GOOD_SETTINGS, Layout, fds_disk, layout, nes_rom, plan_for, play_input, selection, snapshot_for,
};
use std::os::unix::fs::PermissionsExt;

/// A fake Mesen that exits at once. Only ever reached through a fully
/// passing preflight; it is a stand-in, never the real emulator.
fn fake_program(layout: &Layout) {
    std::fs::write(&layout.exe, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&layout.exe, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn ready(layout: &Layout, rom: &Path) -> (LaunchPlan, LaunchCandidate) {
    let selection = selection(rom);
    let plan = plan_for(
        &selection,
        &snapshot_for(&selection, layout.roots(), &layout.evidence("2.1.1")),
    );
    let candidate = plan.candidates[0].clone();
    assert_eq!(
        candidate.readiness,
        LaunchReadiness::Ready,
        "{:?}",
        candidate.blockers
    );
    (plan, candidate)
}

#[test]
fn a_ready_nes_cartridge_is_offered_and_launches_through_core_preflight() {
    let layout = layout(GOOD_SETTINGS);
    fake_program(&layout);
    let rom = nes_rom(&layout.root);
    let (plan, candidate) = ready(&layout, &rom);
    let request = offer_for(&plan, &candidate).unwrap().unwrap();
    assert_eq!(request.key(), (rom.clone(), "mesen".to_string()));
    let mut process = request
        .execute_with(layout.roots(), &layout.evidence("2.1.1"))
        .unwrap();
    let started = std::time::Instant::now();
    while process.poll().is_none() {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn click_time_drift_is_refused_and_nothing_starts() {
    let layout = layout(GOOD_SETTINGS);
    fake_program(&layout);
    let rom = nes_rom(&layout.root);
    let (plan, candidate) = ready(&layout, &rom);
    let store = layout.evidence("2.1.1");
    let offer = || offer_for(&plan, &candidate).unwrap().unwrap();

    // No current version check at click time.
    let error = offer()
        .execute_with(layout.roots(), &[])
        .err()
        .expect("launch must be refused");
    assert!(error.contains("Check the Mesen version again"), "{error}");
    // A Mesen 1 record does not authorise the Mesen 2 contract.
    let error = offer()
        .execute_with(layout.roots(), &layout.evidence("0.9.9"))
        .err()
        .expect("launch must be refused");
    assert!(error.contains("Check the Mesen version again"), "{error}");
    // Settings switched to forwarding after Play was offered.
    std::fs::write(
        layout.profile.join("settings.json"),
        r#"{"Preferences":{"SingleInstance":true}}"#,
    )
    .unwrap();
    let error = offer()
        .execute_with(layout.roots(), &store)
        .err()
        .expect("launch must be refused");
    assert!(error.contains("Single instance"), "{error}");
    std::fs::write(layout.profile.join("settings.json"), GOOD_SETTINGS).unwrap();
    // The program replaced after its version was checked.
    std::fs::write(&layout.exe, "#!/bin/sh\nexit 1 # another build\n").unwrap();
    let error = offer()
        .execute_with(layout.roots(), &store)
        .err()
        .expect("launch must be refused");
    assert!(error.contains("Check the Mesen version again"), "{error}");
    fake_program(&layout);
    // The game file changed after Play was offered.
    let request = offer_for(&plan, &candidate).unwrap().unwrap();
    let mut bytes = std::fs::read(&rom).unwrap();
    bytes.push(0);
    std::fs::write(&rom, bytes).unwrap();
    let error = request
        .execute_with(layout.roots(), &layout.evidence("2.1.1"))
        .err()
        .expect("launch must be refused");
    assert!(error.contains("Mesen was not started"), "{error}");
}

#[test]
fn only_ready_direct_nes_media_with_a_resolved_identity_is_offered() {
    let layout = layout(GOOD_SETTINGS);
    let rom = nes_rom(&layout.root);
    let (plan, candidate) = ready(&layout, &rom);
    let refused = |plan: &LaunchPlan, candidate: &LaunchCandidate| {
        matches!(offer_for(plan, candidate), Some(Err(_)))
    };
    let mut archive = candidate.clone();
    archive.content.container = Some(LaunchContainerKind::Archive);
    assert!(refused(&plan, &archive));
    let mut warned = candidate.clone();
    warned.readiness = LaunchReadiness::ReadyWithWarnings;
    assert!(refused(&plan, &warned));
    let mut other_system = plan.clone();
    other_system.platform_id = Some("SNES".into());
    assert!(refused(&other_system, &candidate));
    let mut unknown = plan.clone();
    unknown.game_key = None;
    assert!(refused(&unknown, &candidate));
    // An FDS disk whose BIOS is not verified is never offered.
    let fds = fds_disk(&layout.root);
    let mut disk = candidate.clone();
    disk.content.resolved_path = Some(fds);
    disk.firmware = FirmwareReadiness::Unknown;
    assert!(
        offer_for(&plan, &disk)
            .unwrap()
            .err()
            .unwrap()
            .contains("verified Famicom Disk System BIOS")
    );
    // Not a Mesen candidate at all: no offer.
    let mut retroarch = candidate;
    retroarch.target = LaunchTarget::Standalone {
        adapter_id: "snes9x",
        profile_id: "snes9x:/x".into(),
        profile_path: None,
    };
    assert!(offer_for(&plan, &retroarch).is_none());
}

#[test]
fn mesen_is_opt_in_and_never_the_default_beside_another_route() {
    let layout = layout(GOOD_SETTINGS);
    let rom = nes_rom(&layout.root);
    let (mut plan, _) = ready(&layout, &rom);
    assert_eq!(
        plan.candidates[0].preference,
        archivefs_core::launch::CandidatePreference::SoleEligible
    );
    // Another route exists, so the planner left Mesen undecided: Play must
    // not start it by default.
    plan.candidates[0].preference = archivefs_core::launch::CandidatePreference::Undetermined;
    assert!(!matches!(
        crate::launch_readiness_page::gamer_play_action(&play_input(plan.clone())),
        crate::launch_readiness_page::GamerPlayAction::Launch(_)
    ));
    // Chosen explicitly, it is used.
    plan.candidates[0].preference = archivefs_core::launch::CandidatePreference::Remembered;
    assert!(matches!(
        crate::launch_readiness_page::gamer_play_action(&play_input(plan)),
        crate::launch_readiness_page::GamerPlayAction::Launch(_)
    ));
}

#[test]
fn the_version_check_reads_and_records_without_running_mesen() {
    let layout = layout(GOOD_SETTINGS);
    // A program file that is not an ELF build: refused and reported, and
    // nothing is recorded.
    fake_program(&layout);
    let store = layout
        .root
        .join("emuwiz-config/mesen_version_evidence.json");
    let message = check_versions(&layout.roots(), &store).unwrap();
    assert!(
        message.contains(&layout.exe.display().to_string()),
        "{message}"
    );
    assert!(
        archivefs_core::launch::mesen_version::load_version_store(&store)
            .unwrap()
            .is_empty()
    );
    // An ELF-headed file carrying Mesen's embedded attributes is recorded.
    let mut bytes = b"\x7fELF".to_vec();
    bytes.resize(4096, 0);
    for text in [
        "(C) 2014-2025 Sour",
        "2.1.1",
        "2.1.1+137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1",
    ] {
        bytes.push((text.len() * 2) as u8);
        bytes.extend_from_slice(text.as_bytes());
    }
    std::fs::write(&layout.exe, bytes).unwrap();
    std::fs::set_permissions(&layout.exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    let message = check_versions(&layout.roots(), &store).unwrap();
    assert!(message.contains("Mesen 2.1.1"), "{message}");
    assert!(message.contains("not proof"), "{message}");
    let recorded = archivefs_core::launch::mesen_version::load_version_store(&store).unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].executable, layout.exe);
}
