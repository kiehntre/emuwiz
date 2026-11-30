use super::super::tests::{archive, fixture, frame, text};
use super::*;
use archivefs_core::job_progress::ProgressReporter;
use std::io::Write;

const ROM: &[u8] = b"SEGA MEGA DRIVE synthetic rom bytes 0123456789";

fn game(root: &Path, id: i64, name: &str, system: &str, body: &[u8]) -> Game {
    let path = root.join(name);
    std::fs::write(&path, body).unwrap();
    let mut row = archive(id, name, Some(system));
    row.absolute_path = path;
    row.relative_path = name.into();
    let mut game = Game::from_archive(row);
    game.platform = system.into();
    game
}

fn zip() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer
        .start_file("Game (USA).md", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(ROM).unwrap();
    writer.finish().unwrap().into_inner()
}

fn check(games: &[Game]) -> ArchiveLooseScanReport {
    let mut sink = |_| {};
    scan(
        &candidates(games),
        &AtomicBool::new(false),
        &mut ProgressReporter::new(&mut sink),
    )
    .unwrap()
}

fn shown(app: &mut App, context: &egui::Context) -> String {
    text(&frame(context, app, [1024.0, 2400.0])).join("\n")
}

#[test]
fn the_duplicates_page_explains_matches_and_offers_no_way_to_change_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let games = [
        game(&root, 1, "Game (USA).zip", "Mega Drive", &zip()),
        game(&root, 2, "Game (USA).md", "Mega Drive", ROM),
        game(&root, 3, "Game (Europe).md", "Mega Drive", ROM),
    ];
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Duplicates));
    let page = shown(&mut app, &context);
    assert!(page.contains("Check ZIPs and loose files"));
    assert!(
        !page.contains("Results: ZIPs"),
        "one button until it is used"
    );

    app.equiv.zips.shown = Some(check(&games).into());
    let page = shown(&mut app, &context);
    for expected in [
        "Possible saving",
        "never both",
        "Same game (1)",
        "Different label (1)",
        "Different title (0)",
        "Results: ZIPs and loose files",
    ] {
        assert!(page.contains(expected), "{expected}: {page}");
    }
    for word in ["Preview quarantine", "Move to quarantine", "Delete"] {
        assert!(!page.contains(word), "{word}");
    }
    assert!(!page.contains("Game (Europe).md"));
    assert!(page.contains("published library"));

    app.equiv.zips.show = Show::Labels;
    let page = shown(&mut app, &context);
    assert!(page.contains("Game (Europe).md"));
    assert!(page.contains("kept apart and not counted"));
    assert!(games.iter().all(|g| g.archive.absolute_path.is_file()));
}

#[test]
fn arcade_sets_and_missing_files_are_not_offered() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut games = vec![
        game(&root, 1, "Game (USA).zip", "Arcade", &zip()),
        game(&root, 2, "Game (USA).md", "Mega Drive", ROM),
    ];
    assert!(check(&games).matches.is_empty());
    games[0].platform = "Mega Drive".into();
    assert_eq!(check(&games).matches.len(), 1);
    games[1].archive.last_verified_missing_at = Some("2026-11-30".into());
    assert!(check(&games).matches.is_empty());
}

#[test]
fn results_are_dropped_when_files_move_and_a_late_answer_is_ignored() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.equiv.zips.job = Some(7);
    app.forget_duplicate_results();
    assert!(app.equiv.zips.job.is_none());
    app.zip_loose_scan_done(7, ArchiveLooseScanReport::default());
    assert!(app.equiv.zips.shown.is_none());

    app.equiv.zips.job = Some(8);
    app.zip_loose_scan_failed(8, "boom");
    assert_eq!(app.equiv.zips.error.as_deref(), Some("boom"));
    app.equiv.zips.job = Some(9);
    app.zip_loose_scan_done(9, ArchiveLooseScanReport::default());
    assert!(app.equiv.zips.shown.is_some());
    app.forget_duplicate_results();
    assert!(app.equiv.zips.shown.is_none());
}

#[test]
fn copies_of_an_unknown_system_are_listed_apart() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut games = [
        game(&root, 1, "Game (USA).zip", "Mega Drive", &zip()),
        game(&root, 2, "Game (USA).md", "Mega Drive", ROM),
    ];
    for game in &mut games {
        game.platform = UNKNOWN_PLATFORM.into();
    }
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Duplicates));
    app.equiv.zips.shown = Some(check(&games).into());
    let page = shown(&mut app, &context);
    assert!(page.contains("Same game (0)") && page.contains("Other system or type (1)"));
    assert!(!page.contains("Possible saving"));
}

#[test]
fn dropping_results_stops_a_running_check() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let id = app.activity.queue_with(
        TITLE,
        Route::Section(Section::Duplicates),
        CancelPolicy::SafeNow,
    );
    let flag = app.job_cancel_flag(id);
    app.equiv.zips.job = Some(id);
    app.forget_duplicate_results();
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    assert!(app.equiv.zips.job.is_none());
}

#[test]
fn the_check_answers_through_the_real_worker() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let games = [
        game(&root, 1, "Game (USA).zip", "Mega Drive", &zip()),
        game(&root, 2, "Game (USA).md", "Mega Drive", ROM),
    ];
    let backend = super::super::backend::Backend::start(egui::Context::default());
    backend
        .send(
            5,
            Command::ZipLooseScan {
                files: candidates(&games),
                cancel: Default::default(),
            },
        )
        .unwrap();
    let (progress, outcome) = super::super::tests::drain(&backend, 5);
    outcome.unwrap();
    assert!(
        progress
            .iter()
            .any(|p| p.phase == "Comparing contents" && p.total == Some(1))
    );
}

#[test]
fn a_stopped_zip_check_leaves_other_work_on_its_way() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _taken) = std::sync::mpsc::channel();
    let (answers, rx) = std::sync::mpsc::channel();
    app.backend = super::super::backend::Backend::with_channels(requests, rx);
    let id = app.activity.queue_with(
        TITLE,
        Route::Section(Section::Duplicates),
        CancelPolicy::SafeNow,
    );
    app.equiv.zips.job = Some(id);
    app.detail_pending = Some(3);
    answers
        .send(super::super::backend::Event::Finished {
            id,
            outcome: Err(super::super::activity::CANCELLED.into()),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.equiv.zips.job.is_none());
    assert!(app.detail_failed.is_none() && app.detail_pending == Some(3));
}
