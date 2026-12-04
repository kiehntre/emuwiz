//! Play on a game whose storage lists the file but no longer delivers it:
//! the press returns at once, the answer comes within the probe's deadline,
//! nothing is launched and the stopped reader is gone.

use super::*;
use launch_readiness_summary::source_availability::{Answer, SourceCheck, tests::real_prober};
use std::time::{Duration, Instant};

/// A pipe nobody writes to: listed at once, and opening it for reading
/// blocks in the kernel for ever, as an aged-out remote file's read does.
fn stalling(dir: &Path) -> PathBuf {
    let pipe = dir.join("aged-out.zip");
    let made = std::process::Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap();
    assert!(made.success());
    pipe
}

fn selected(path: &Path, deadline: Duration) -> NativeWorkflows {
    let mut workflows = NativeWorkflows::new(egui::Context::default());
    workflows.selected_game = Some(7);
    workflows.selected = Some(path.to_path_buf());
    workflows.source_check = SourceCheck::with_prober(real_prober(deadline)).into();
    workflows
}

#[test]
fn play_on_an_aged_out_file_answers_within_the_deadline_and_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = stalling(dir.path());
    let mut workflows = selected(&path, Duration::from_millis(600));
    workflows.offer_play_for_test = Some(7);
    let context = egui::Context::default();

    // The press itself never waits for the storage.
    let pressed = Instant::now();
    let route = workflows.readiness_action_route(&context, ReadinessAction::Play, 7);
    assert!(pressed.elapsed() < Duration::from_millis(500));
    // It waits on the card it was pressed on: no Launch page, nothing started.
    assert_eq!(route, None);
    assert!(workflows.play_waits_for_source());
    assert!(workflows.pending_on_card);
    assert!(!workflows.launch_was_requested(7));

    // Each later frame asks again without blocking, until the answer is in.
    let outcome = loop {
        let frame = Instant::now();
        let outcome = workflows.try_play(7);
        assert!(frame.elapsed() < Duration::from_millis(500));
        if outcome != PlayOutcome::Waiting {
            break outcome;
        }
        assert!(pressed.elapsed() < Duration::from_secs(8), "no answer");
        std::thread::sleep(Duration::from_millis(10));
    };
    // The deadline and the grace: never the half minute of the read itself.
    assert!(pressed.elapsed() < Duration::from_secs(5));
    assert_eq!(outcome, PlayOutcome::Blocked);
    assert!(workflows.source_refused);
    assert!(!workflows.launch_was_requested(7));

    // The answer on the card: aged out, and the reader stopped and reaped.
    let answer = workflows.source_check.borrow_mut().poll(&path, None);
    let Answer::Known(result) = answer else {
        panic!("no answer kept");
    };
    assert_eq!(
        result.availability,
        archivefs_core::source_availability::Availability::AgedOut
    );
    assert!(result.reader_ended);
    assert_eq!(result.bytes_read, 0);
    let mut summary = launch_readiness_summary::not_started_summary();
    workflows.note_source_availability(&mut summary, &path, None);
    assert_eq!(summary.headline, "Not available right now");
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::RecheckReadiness)
    );
}

#[test]
fn a_refused_play_stays_on_its_card_and_recheck_asks_the_storage_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = stalling(dir.path());
    let mut workflows = selected(&path, Duration::from_millis(300));
    workflows.offer_play_for_test = Some(7);
    let context = egui::Context::default();
    assert_eq!(
        workflows.readiness_action_route(&context, ReadinessAction::Play, 7),
        None
    );
    let until = Instant::now() + Duration::from_secs(8);
    while workflows.play_pending() == Some(7) && Instant::now() < until {
        workflows.continue_card_play(&context, 7);
        std::thread::sleep(Duration::from_millis(10));
    }
    // Refused for its storage: the Launch page is not opened for it.
    assert_eq!(workflows.play_pending(), None);
    assert_eq!(workflows.take_card_play_route(&context, 7), None);
    assert!(!workflows.launch_was_requested(7));

    // The file is there again (a real file now): the retry finds it.
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"data").unwrap();
    workflows.source_check.borrow_mut().forget();
    let until = Instant::now() + Duration::from_secs(8);
    let answer = loop {
        match workflows
            .source_check
            .borrow_mut()
            .poll(&path, Some(&context))
        {
            Answer::Pending if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            answer => break answer,
        }
    };
    assert!(matches!(answer, Answer::Known(result) if result.availability.playable()));
}

#[test]
fn a_game_on_local_storage_is_never_held_back_by_the_storage_check() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"data").unwrap();
    let mut workflows = NativeWorkflows::new(egui::Context::default());
    workflows.selected_game = Some(7);
    workflows.selected = Some(path);
    assert_eq!(workflows.source_gate(Instant::now()), None);
    assert!(!workflows.waiting_for_source);
}
