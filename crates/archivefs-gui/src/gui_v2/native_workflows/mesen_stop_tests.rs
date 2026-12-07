//! Blue launch-page Stop for a running Mesen while launch/readiness UI is disabled.
use super::cemu_stop_tests::{click, frame, visible_center};
use super::*;
use crate::launch_readiness_page::mesen::tests::running_session;

#[test]
fn mesen_stop_is_usable_on_the_blue_launch_page_while_a_launch_is_active() {
    let (_layout, rom, process) = running_session();
    let original = std::fs::read(&rom).unwrap();
    let pid = process.pid;
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    workflows
        .app
        .launch_standalone
        .track_test_mesen(rom.clone(), process);
    assert!(workflows.launch_active());
    frame(&context, &mut workflows, &rom, vec![]);
    let output = frame(&context, &mut workflows, &rom, vec![]);
    visible_center(&output, &format!("Mesen running · PID {pid}"));
    let stop = visible_center(&output, "Stop Mesen");
    click(&context, &mut workflows, &rom, stop);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while workflows.app.launch_standalone.is_active() {
        workflows.app.launch_standalone.poll();
        assert!(
            std::time::Instant::now() < deadline,
            "Stop on the Blue launch page did not end the Mesen EmuWiz started"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(std::fs::read(&rom).unwrap(), original);
}
