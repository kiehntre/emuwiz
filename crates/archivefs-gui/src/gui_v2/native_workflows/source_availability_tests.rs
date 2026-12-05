//! Play on a game whose storage lists the file but no longer delivers it:
//! the press returns at once, the answer comes within the probe's deadline,
//! nothing is launched and the stopped reader is gone.

use super::*;
use archivefs_core::save_library::storage::Storage;
use launch_readiness_summary::source_availability::{Answer, SourceCheck, tests::real_prober};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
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
    workflows.source_check = Box::new(SourceCheck::with_prober(real_prober(deadline)).into());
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
    // The production classifier, on a real file in a temporary folder.
    assert_eq!(
        archivefs_core::save_library::storage::Mounts::live()
            .place(&path)
            .storage,
        Storage::Local,
        "precondition: the temporary folder is on this computer's own disks"
    );
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&asked);
    let prober: launch_readiness_summary::source_availability::Prober =
        Arc::new(move |_: &Path| {
            seen.fetch_add(1, Ordering::SeqCst);
            panic!("a local file is never probed")
        });
    let mut workflows = NativeWorkflows::new(egui::Context::default());
    workflows.selected_game = Some(7);
    workflows.selected = Some(path.clone());
    workflows.source_check = Box::new(SourceCheck::with_live_classifier(prober).into());
    assert_eq!(workflows.source_gate(Instant::now()), None);
    assert!(!workflows.waiting_for_source);
    assert_eq!(
        workflows.launch_page_source(&path, LaunchPress::None),
        LaunchPageSource::Open
    );
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

fn launch_frame(
    context: &egui::Context,
    workflows: &mut NativeWorkflows,
    path: &Path,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        },
        |context| {
            egui::CentralPanel::default().show(context, |ui| {
                workflows.show_launch(ui, 1, path, None, &mut Activity::default());
            });
        },
    )
}

fn text_at(output: &egui::FullOutput, wanted: &str) -> Option<egui::Pos2> {
    fn visit(shape: &egui::epaint::Shape, wanted: &str) -> Option<egui::Pos2> {
        match shape {
            egui::epaint::Shape::Text(text) if text.galley.text().contains(wanted) => {
                Some(text.pos + text.galley.size() / 2.0)
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().find_map(|s| visit(s, wanted)),
            _ => None,
        }
    }
    output.shapes.iter().find_map(|s| visit(&s.shape, wanted))
}

#[test]
fn the_launch_page_refuses_to_launch_from_storage_that_is_not_delivering() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"synthetic game").unwrap();
    // A stand-in for the storage: not delivering until the test says so.
    let delivering = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let now = Arc::clone(&delivering);
    let prober: launch_readiness_summary::source_availability::Prober =
        Arc::new(move |_: &Path| {
            std::thread::sleep(Duration::from_millis(30));
            archivefs_core::source_availability::ProbeResult {
                availability: if now.load(Ordering::SeqCst) {
                    archivefs_core::source_availability::Availability::Available
                } else {
                    archivefs_core::source_availability::Availability::AgedOut
                },
                storage: Storage::Remote,
                elapsed: Duration::from_millis(30),
                bytes_read: 0,
                reader_ended: true,
                detail: "synthetic answer".into(),
            }
        });
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    workflows.source_check = Box::new(SourceCheck::with_prober(prober).into());

    // Asked when the page is drawn: the launch panel waits for the answer.
    let output = launch_frame(&context, &mut workflows, &path, Vec::new());
    assert_eq!(workflows.launch_panel_enabled, Some(false));
    assert!(text_at(&output, "Checking that this game's storage").is_some());

    let until = Instant::now() + Duration::from_secs(8);
    let output = loop {
        let output = launch_frame(&context, &mut workflows, &path, Vec::new());
        if text_at(&output, "Not available right now").is_some() {
            break output;
        }
        assert!(Instant::now() < until, "no refusal shown");
        std::thread::sleep(Duration::from_millis(10));
    };
    // Refused: every launch button on the page is off and nothing started.
    assert_eq!(workflows.launch_panel_enabled, Some(false));
    assert!(matches!(
        workflows.launch_page_source(&path, LaunchPress::None),
        LaunchPageSource::Refused(_)
    ));
    assert!(!workflows.launch_active());
    // The refusal is kept: drawing the page again asks nothing more.
    for _ in 0..5 {
        launch_frame(&context, &mut workflows, &path, Vec::new());
    }
    assert_eq!(workflows.launch_panel_enabled, Some(false));

    // The storage delivers again: asking again from the page opens it.
    delivering.store(true, Ordering::SeqCst);
    let again = text_at(&output, "Check the storage again").expect("a way to ask again");
    for pressed in [true, false] {
        launch_frame(
            &context,
            &mut workflows,
            &path,
            vec![
                egui::Event::PointerMoved(again),
                egui::Event::PointerButton {
                    pos: again,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    let until = Instant::now() + Duration::from_secs(8);
    while workflows.launch_panel_enabled != Some(true) {
        assert!(Instant::now() < until, "the panel never opened");
        std::thread::sleep(Duration::from_millis(10));
        launch_frame(&context, &mut workflows, &path, Vec::new());
    }
}

#[test]
fn play_on_an_expired_answer_runs_a_new_bounded_check_first() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"data").unwrap();
    // The real probe and reader, with a short deadline.
    let mut workflows = selected(&path, Duration::from_millis(600));
    let finished = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .expect("a clock this far along");
    let stale = archivefs_core::source_availability::ProbeResult {
        availability: archivefs_core::source_availability::Availability::Available,
        storage: Storage::Remote,
        elapsed: Duration::from_millis(5),
        bytes_read: 0,
        reader_ended: true,
        detail: "an answer from a minute ago".into(),
    };
    workflows
        .source_check
        .borrow_mut()
        .inject_finished(&path, stale, finished);
    // Pressed now: the old answer is not enough, a new check runs first.
    let pressed = Instant::now();
    assert_eq!(workflows.source_gate(pressed), Some(PlayOutcome::Waiting));
    assert!(workflows.waiting_for_source);
    let gate = loop {
        let gate = workflows.source_gate(pressed);
        if gate != Some(PlayOutcome::Waiting) {
            break gate;
        }
        assert!(pressed.elapsed() < Duration::from_secs(5), "unbounded");
        std::thread::sleep(Duration::from_millis(10));
    };
    // The new answer lets Play go on, and it is the new one.
    assert_eq!(gate, None);
    let Answer::Known(answer) = workflows.source_check.borrow_mut().poll(&path, None) else {
        panic!("no answer kept");
    };
    assert_ne!(answer.detail, "an answer from a minute ago");
    assert!(answer.reader_ended);
}

/// A probe that counts its calls and answers as `delivering` says.
fn switchable() -> (
    launch_readiness_summary::source_availability::Prober,
    Arc<AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let count = Arc::new(AtomicUsize::new(0));
    let delivering = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (seen, now) = (Arc::clone(&count), Arc::clone(&delivering));
    let prober: launch_readiness_summary::source_availability::Prober =
        Arc::new(move |_: &Path| {
            seen.fetch_add(1, Ordering::SeqCst);
            archivefs_core::source_availability::ProbeResult {
                availability: if now.load(Ordering::SeqCst) {
                    archivefs_core::source_availability::Availability::Available
                } else {
                    archivefs_core::source_availability::Availability::AgedOut
                },
                storage: Storage::Remote,
                elapsed: Duration::from_millis(1),
                bytes_read: 0,
                reader_ended: true,
                detail: "synthetic answer".into(),
            }
        });
    (prober, count, delivering)
}

/// A Launch page whose game has answered once, and whose answer is now
/// older than Play would take.
fn launch_page_with_an_expired_answer(
    path: &Path,
) -> (
    egui::Context,
    NativeWorkflows,
    Arc<AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let (prober, count, delivering) = switchable();
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    workflows.launch_test_button = true;
    workflows.source_check = Box::new(SourceCheck::with_prober(prober).into());
    let until = Instant::now() + Duration::from_secs(8);
    while workflows.launch_panel_enabled != Some(true) {
        assert!(Instant::now() < until, "the first answer never came");
        launch_frame(&context, &mut workflows, path, Vec::new());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let expired = archivefs_core::source_availability::ProbeResult {
        availability: archivefs_core::source_availability::Availability::Available,
        storage: Storage::Remote,
        elapsed: Duration::from_millis(1),
        bytes_read: 0,
        reader_ended: true,
        detail: "an answer from 30 s ago".into(),
    };
    let finished = Instant::now()
        .checked_sub(Duration::from_secs(30))
        .expect("a clock this far along");
    workflows
        .source_check
        .borrow_mut()
        .inject_finished(path, expired, finished);
    (context, workflows, count, delivering)
}

fn press_at(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
    vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        },
    ]
}

#[test]
fn an_open_launch_page_starts_no_probe_as_its_answer_ages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"synthetic game").unwrap();
    let (context, mut workflows, count, _) = launch_page_with_an_expired_answer(&path);
    // Left open, drawn again and again with an answer 30 s old: nothing is
    // asked, and the launch buttons stay on.
    for _ in 0..50 {
        launch_frame(&context, &mut workflows, &path, Vec::new());
        assert_eq!(workflows.launch_panel_enabled, Some(true));
    }
    std::thread::sleep(Duration::from_millis(50));
    launch_frame(&context, &mut workflows, &path, Vec::new());
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "the page asked again by itself"
    );
}

#[test]
fn a_launch_pressed_on_an_expired_answer_checks_first_then_launches() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"synthetic game").unwrap();
    let (context, mut workflows, count, _) = launch_page_with_an_expired_answer(&path);
    let output = launch_frame(&context, &mut workflows, &path, Vec::new());
    let button = text_at(&output, TEST_LAUNCH).expect("the stand-in launch button");
    // The press asks the storage; nothing is launched on a press.
    launch_frame(&context, &mut workflows, &path, press_at(button, true));
    assert_eq!(workflows.test_launches, 0);
    let until = Instant::now() + Duration::from_secs(8);
    while count.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < until, "the press did not ask");
        std::thread::sleep(Duration::from_millis(5));
    }
    while !matches!(
        workflows.source_check.borrow_mut().poll(&path, None),
        launch_readiness_summary::source_availability::Answer::Known(_)
    ) {
        assert!(Instant::now() < until, "no answer");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Answered: the release launches.
    launch_frame(&context, &mut workflows, &path, press_at(button, false));
    assert_eq!(workflows.test_launches, 1);
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[test]
fn a_launch_pressed_on_an_expired_answer_is_refused_when_the_storage_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"synthetic game").unwrap();
    let (context, mut workflows, count, delivering) = launch_page_with_an_expired_answer(&path);
    let output = launch_frame(&context, &mut workflows, &path, Vec::new());
    let button = text_at(&output, TEST_LAUNCH).expect("the stand-in launch button");
    delivering.store(false, Ordering::SeqCst);
    launch_frame(&context, &mut workflows, &path, press_at(button, true));
    let until = Instant::now() + Duration::from_secs(8);
    while count.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < until, "the press did not ask");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    let output = launch_frame(&context, &mut workflows, &path, press_at(button, false));
    assert_eq!(workflows.test_launches, 0);
    assert_eq!(workflows.launch_panel_enabled, Some(false));
    assert!(text_at(&output, "Not available right now").is_some());
}
