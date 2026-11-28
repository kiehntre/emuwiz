use super::super::tests::{archive, fixture, frame, text};
use super::*;
use archivefs_core::repair::scan_exact_duplicates;
use archivefs_core::safe_read::TrustedRoots;
use std::collections::HashSet;
use std::sync::Arc;

struct Bench {
    temp: tempfile::TempDir,
    games: Vec<Game>,
}

impl Bench {
    fn new() -> Self {
        Self {
            temp: tempfile::tempdir().unwrap(),
            games: Vec::new(),
        }
    }
    fn add(&mut self, name: &str, system: &str, body: &[u8]) -> PathBuf {
        let path = self.temp.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        let title = path.file_stem().unwrap().to_string_lossy().into_owned();
        let mut row = archive(self.games.len() as i64 + 1, &title, Some(system));
        row.absolute_path = path.clone();
        row.relative_path = name.into();
        let mut game = Game::from_archive(row);
        game.platform = system.into();
        self.games.push(game);
        path
    }
    fn report(&self) -> DuplicateReport {
        let files: Vec<PathBuf> = self
            .games
            .iter()
            .map(|game| game.archive.absolute_path.clone())
            .collect();
        let scan = scan_exact_duplicates(
            &files,
            &TrustedRoots::from_paths(vec![self.temp.path().to_path_buf()]),
            &[],
            &BTreeSet::new(),
            None,
        );
        build_report(scan, &self.games, &BTreeSet::new())
    }
}

fn app_with(report: DuplicateReport, ignore_path: PathBuf) -> (egui::Context, App) {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Duplicates);
    app.duplicate_report = Some(report);
    app.duplicate_review.ignore_path = Some(ignore_path);
    (context, app)
}

const SIZE: [f32; 2] = [1280.0, 4000.0];

#[test]
fn arcade_and_published_copies_are_protected_and_verified_evidence_is_used() {
    let mut bench = Bench::new();
    bench.add("mame/a.zip", "Arcade", b"arcade set");
    bench.add("fbneo/a.zip", "Arcade", b"arcade set");
    let original = bench.add("n64/Game.z64", "N64", b"nintendo");
    bench.add("n64/Game (copy 1).z64", "N64", b"nintendo");
    bench.add("gb/Twin.gb", "Game Boy", b"two systems");
    bench.add("gbc/Twin.gb", "Game Boy Color", b"two systems");
    let report = bench.report();
    let by_size = |size: usize| {
        report
            .exact_groups
            .iter()
            .find(|group| group.size_bytes == size as u64)
            .unwrap()
    };
    let arcade = by_size(10);
    assert!(matches!(
        arcade.readiness,
        GroupQuarantineReadiness::Blocked(_)
    ));
    for member in &arcade.members {
        assert!(matches!(
            apply_user_choice(arcade, &member.path).unwrap().readiness,
            GroupQuarantineReadiness::Blocked(_)
        ));
    }
    assert_eq!(
        by_size(8).recommendation.retained_path(),
        Some(original.as_path())
    );
    assert!(by_size(11).recommendation.retained_path().is_none());

    // A published library's file is never the one that moves.
    let files: Vec<PathBuf> = bench
        .games
        .iter()
        .map(|g| g.archive.absolute_path.clone())
        .collect();
    let scan = scan_exact_duplicates(
        &files,
        &TrustedRoots::from_paths(vec![bench.temp.path().to_path_buf()]),
        &[],
        &BTreeSet::new(),
        None,
    );
    let copy = files[3].clone();
    let report = build_report(scan, &bench.games, &BTreeSet::from([copy]));
    let group = report
        .exact_groups
        .iter()
        .find(|g| g.size_bytes == 8)
        .unwrap();
    assert!(
        group.recommendation.retained_path().is_none(),
        "the published copy and the copy marker disagree"
    );
    assert!(matches!(
        apply_user_choice(group, &original).unwrap().readiness,
        GroupQuarantineReadiness::Blocked(_)
    ));
}

#[test]
fn ignored_groups_are_remembered_come_back_for_a_new_copy_and_never_overwrite_an_unknown_file() {
    let mut bench = Bench::new();
    bench.add("a/Game.z64", "N64", b"nintendo");
    bench.add("b/Game.z64", "N64", b"nintendo");
    let saved = bench.temp.path().join("settings").join(IGNORE_FILE);
    let report = bench.report();
    let (context, mut app) = app_with(report.clone(), saved.clone());
    frame(&context, &mut app, SIZE);
    app.duplicate_review.ignore(&report.exact_groups[0]);
    assert!(saved.is_file());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Ignored (1)"), "{strings:?}");
    assert!(strings.iter().any(|s| s == "All groups (0)"));
    assert!(strings.iter().any(|s| s == "Redundant data: 0 B"));

    // A new session reads the same choice back.
    let (context, mut app) = app_with(report.clone(), saved.clone());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Ignored (1)"));
    app.duplicate_review.show = Show::Ignored;
    app.duplicate_review.view = None;
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Stop ignoring"));
    assert!(!strings.iter().any(|s| s.starts_with("Preview quarantine")));

    // A third copy is something the person has not seen.
    bench.add("c/Game.z64", "N64", b"nintendo");
    let (context, mut app) = app_with(bench.report(), saved.clone());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "All groups (1)"));

    // A file this build cannot read is reported and left exactly as it is.
    std::fs::write(&saved, b"{\"version\":99,\"ignored\":[]}").unwrap();
    let (context, mut app) = app_with(report.clone(), saved.clone());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s.contains("could not be read")));
    app.duplicate_review.ignore(&report.exact_groups[0]);
    assert!(!app.duplicate_review.is_ignored(&report.exact_groups[0]));
    assert_eq!(
        std::fs::read(&saved).unwrap(),
        b"{\"version\":99,\"ignored\":[]}"
    );
}

#[test]
fn the_page_totals_sorts_filters_and_pages_every_group() {
    let mut bench = Bench::new();
    for index in 0..PAGE_SIZE + 5 {
        let body = vec![index as u8 + 1; 1000 + index];
        bench.add(&format!("n64/Game {index:02}x.z64"), "N64", &body);
        bench.add(&format!("n64/Game {index:02}x (copy 1).z64"), "N64", &body);
    }
    bench.add("gb/Odd.gb", "Game Boy", &[9; 50]);
    bench.add("gb/Even.gb", "Game Boy", &[9; 50]);
    let report = bench.report();
    let redundant: u64 = (0..PAGE_SIZE as u64 + 5).map(|i| 1000 + i).sum::<u64>() + 50;
    let saved = bench.temp.path().join("settings.json");
    let (context, mut app) = app_with(report, saved);
    let strings = text(&frame(&context, &mut app, SIZE));
    let groups = PAGE_SIZE + 6;
    assert!(
        strings
            .iter()
            .any(|s| s == &format!("All groups ({groups})")),
        "{strings:?}"
    );
    assert!(
        strings
            .iter()
            .any(|s| s == &format!("Ready to preview ({})", groups - 1))
    );
    assert!(strings.iter().any(|s| s == "Choose a copy (1)"));
    assert!(
        strings
            .iter()
            .any(|s| s == &format!("{groups} groups · Page 1 of 2"))
    );
    assert!(strings.iter().any(|s| s == "Actually recovered: 0 B"));
    let view = app.duplicate_review.view.as_ref().unwrap();
    assert_eq!(view.space.redundant, redundant);
    assert!(view.space.recoverable >= redundant - 50, "allocated blocks");
    let first = |app: &App| {
        let index = app.duplicate_review.view.as_ref().unwrap().shown[0];
        app.duplicate_report.as_ref().unwrap().groups[index].size_bytes
    };
    assert_eq!(first(&app), 1000 + PAGE_SIZE as u64 + 4, "largest first");

    let set = |app: &mut App, change: &dyn Fn(&mut State)| {
        change(&mut app.duplicate_review);
        app.duplicate_review.view = None;
    };
    set(&mut app, &|state| state.sort = Sort::Name);
    frame(&context, &mut app, SIZE);
    assert_eq!(first(&app), 50, "Even/Odd sorts before Game");
    set(&mut app, &|state| state.page = 1);
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s.contains("Page 2 of 2")));
    set(&mut app, &|state| state.query = "game 03X".into());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert_eq!(app.duplicate_review.view.as_ref().unwrap().shown.len(), 1);
    assert_eq!(app.duplicate_review.page, 0, "an empty page is never shown");
    assert!(
        strings
            .iter()
            .any(|s| s == &format!("All groups ({groups})")),
        "totals cover all"
    );
    set(&mut app, &|state| {
        state.query.clear();
        state.system = Some("Game Boy".into());
    });
    frame(&context, &mut app, SIZE);
    assert_eq!(app.duplicate_review.view.as_ref().unwrap().shown.len(), 1);
    set(&mut app, &|state| {
        state.system = None;
        state.show = Show::NeedsChoice;
    });
    frame(&context, &mut app, SIZE);
    assert_eq!(app.duplicate_review.view.as_ref().unwrap().shown.len(), 1);
}

#[test]
fn the_suggested_copy_can_be_overridden_and_the_preview_uses_the_choice() {
    let mut bench = Bench::new();
    let original = bench.add("n64/Game.z64", "N64", b"nintendo");
    let copy = bench.add("n64/Game (copy 1).z64", "N64", b"nintendo");
    let (context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Suggested"));
    assert!(strings.iter().any(|s| s == "Preview quarantine of 1 copy"));
    assert!(strings.iter().any(|s| s.contains("on this computer")));
    let exact = app.duplicate_report.as_ref().unwrap().exact_groups[0].clone();
    assert_eq!(
        app.duplicate_review.effective(&exact).redundant_paths,
        std::slice::from_ref(&copy)
    );

    app.duplicate_review
        .keepers
        .insert(exact.sha256.clone(), copy.clone());
    app.duplicate_review.view = None;
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Your choice."));
    assert!(strings.iter().any(|s| s == "Undo my choice"));
    assert_eq!(
        app.duplicate_review.effective(&exact).redundant_paths,
        std::slice::from_ref(&original)
    );
    // A choice from an older check that no longer fits is not used.
    app.duplicate_review
        .keepers
        .insert(exact.sha256.clone(), "/gone".into());
    assert_eq!(app.duplicate_review.effective(&exact), exact);
    app.start_duplicate_preview(0);
    assert!(
        app.activity
            .jobs
            .values()
            .any(|job| job.result == Route::Section(Section::Duplicates))
    );
    assert!(original.is_file() && copy.is_file());
}

#[test]
fn after_a_quarantine_only_groups_it_touched_leave_the_page() {
    let mut bench = Bench::new();
    let moved = bench.add("n64/A (copy 1).z64", "N64", b"aaaa");
    bench.add("n64/A.z64", "N64", b"aaaa");
    bench.add("n64/B (copy 1).z64", "N64", b"bbbbb");
    bench.add("n64/B.z64", "N64", b"bbbbb");
    let report = bench.report();
    let rest = report
        .clone()
        .without_groups_holding(&HashSet::from([moved.clone()]))
        .unwrap();
    assert_eq!(rest.groups.len(), 1);
    assert_eq!(rest.groups[0].size_bytes, 5);
    assert_eq!(rest.exact_groups[rest.groups[0].exact_index].size_bytes, 5);
    let all = bench
        .games
        .iter()
        .map(|g| g.archive.absolute_path.clone())
        .collect();
    assert!(report.without_groups_holding(&all).is_none());
}

#[test]
fn quarantined_space_counts_files_still_aside_and_nothing_else() {
    use super::super::quarantine_outcome::tests::partial_failure;
    let mut record = DuplicateRepairRecord {
        transaction: partial_failure(),
        trusted_root: "/games".into(),
        journal_dir: "/journal".into(),
    };
    let applied = record
        .transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::Applied)
        .count();
    for entry in &mut record.transaction.entries {
        entry.identity.size_bytes = 100;
        entry.destination_path = PathBuf::from("/games")
            .join(QUARANTINE_DIRECTORY_NAME)
            .join("x");
    }
    assert_eq!(
        quarantined(std::slice::from_ref(&record)),
        (applied as u64 * 100, applied)
    );
    for entry in &mut record.transaction.entries {
        entry.state = EntryState::RolledBack;
    }
    assert_eq!(quarantined(&[record]), (0, 0));
}

#[test]
fn a_narrow_window_shows_the_page_without_panicking() {
    let mut bench = Bench::new();
    bench.add("n64/Game.z64", "N64", b"nintendo");
    bench.add("n64/Game (copy 1).z64", "N64", b"nintendo");
    let report = bench.report();
    for size in [[1920.0, 1080.0], [1024.0, 600.0], [640.0, 480.0]] {
        let (context, mut app) = app_with(report.clone(), bench.temp.path().join("i.json"));
        app.library = Arc::new(super::super::library::Library::default());
        frame(&context, &mut app, size);
        frame(&context, &mut app, size);
    }
}

// --- Night Watch S06-07: what stays after a move, and that it is proven again ---

use super::super::backend::{
    DuplicateRepairPreview, apply_duplicate_group, prove_duplicate_group_now,
};
use archivefs_core::repair::MultiFileProtection;
use std::sync::atomic::AtomicBool;

fn none() -> BTreeSet<PathBuf> {
    BTreeSet::new()
}

impl Bench {
    fn trusted(&self) -> TrustedRoots {
        TrustedRoots::from_paths(vec![self.temp.path().to_path_buf()])
    }
    fn preview(&self, group: &ExactDuplicateGroup) -> Result<DuplicateRepairPreview, String> {
        Ok(DuplicateRepairPreview {
            proposals: prove_duplicate_group_now(
                group,
                self.temp.path(),
                &self.trusted(),
                None,
                &none,
            )?,
            group: group.clone(),
            trusted_root: self.temp.path().to_path_buf(),
            journal_dir: self.temp.path().join("journals"),
        })
    }
    fn apply(
        &self,
        preview: &DuplicateRepairPreview,
        published: &dyn Fn() -> BTreeSet<PathBuf>,
    ) -> Result<DuplicateRepairRecord, String> {
        let (answers, _rx) = std::sync::mpsc::channel();
        apply_duplicate_group(
            1,
            preview,
            self.trusted(),
            &AtomicBool::new(false),
            published,
            &answers,
        )
    }
    fn pair(&mut self, name: &str, body: &[u8]) -> (PathBuf, PathBuf) {
        (
            self.add(&format!("n64/{name}.z64"), "N64", body),
            self.add(&format!("n64/{name} (copy 1).z64"), "N64", body),
        )
    }
}

/// Settles an Apply of the group with this size the way the worker's answer does.
fn settle(app: &mut App, preview: DuplicateRepairPreview, record: DuplicateRepairRecord) {
    let id = app
        .activity
        .queue("Applying", Route::Section(Section::History), true);
    app.activity.start(id);
    app.repair_job = Some(id);
    app.repair_preview = Some(preview);
    app.duplicate_applied(id, record);
}

fn of_size(app: &App, size: u64) -> Option<ExactDuplicateGroup> {
    app.duplicate_report
        .as_ref()?
        .exact_groups
        .iter()
        .find(|group| group.size_bytes == size)
        .cloned()
}

#[test]
fn consecutive_moves_use_previous_results_marked_as_such_and_undo_drops_them_all() {
    let mut bench = Bench::new();
    let (a, a_copy) = bench.pair("A", b"aaaa");
    let (b, b_copy) = bench.pair("B", b"bbbbb");
    bench.pair("C", b"cccccc");
    let (context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    let fresh = "These are the results of the previous check";
    assert!(
        !text(&frame(&context, &mut app, SIZE))
            .iter()
            .any(|s| s.starts_with(fresh))
    );

    let first = bench.preview(&of_size(&app, 4).unwrap()).unwrap();
    let moved = bench.apply(&first, &none).unwrap();
    settle(&mut app, first, moved.clone());
    assert!(a.is_file() && !a_copy.exists());
    assert!(of_size(&app, 4).is_none(), "the moved group is gone");
    assert!(app.duplicate_report.as_ref().unwrap().from_previous_check);
    assert!(app.repair_preview.is_none());
    assert!(
        text(&frame(&context, &mut app, SIZE))
            .iter()
            .any(|s| s.starts_with(fresh))
    );

    // A second move straight from the retained results.
    let second = bench.preview(&of_size(&app, 5).unwrap()).unwrap();
    let record = bench.apply(&second, &none).unwrap();
    settle(&mut app, second, record);
    assert!(b.is_file() && !b_copy.exists());
    assert!(of_size(&app, 5).is_none() && of_size(&app, 6).is_some());

    // A problem built before the list changed still finds its own group, or none.
    let left = of_size(&app, 6).unwrap().sha256;
    assert_eq!(
        app.duplicate_index_of(&format!("duplicate-2-{left}")),
        Some(0)
    );
    assert_eq!(app.duplicate_index_of("duplicate-0-gone"), None);

    // Undo puts the file back; nothing from before it is offered again.
    let (answers, rx) = std::sync::mpsc::channel();
    let (requests, _keep) = std::sync::mpsc::channel();
    app.backend = super::super::backend::Backend::with_channels(requests, rx);
    let id = app
        .activity
        .queue("Undoing", Route::Section(Section::History), false);
    app.activity.start(id);
    app.undo_generation = 1;
    app.undo_job = Some(super::super::duplicate_undo::DuplicateUndoJob {
        id,
        generation: 1,
        before: moved.clone(),
    });
    let result = super::super::duplicate_undo::undo(moved, &AtomicBool::new(false), 1);
    answers
        .send(super::super::backend::Event::Finished {
            id,
            outcome: Ok(super::super::backend::Payload::DuplicateUndone(Box::new(
                result,
            ))),
        })
        .unwrap();
    app.poll(&context);
    assert_eq!(std::fs::read(&a_copy).unwrap(), b"aaaa");
    assert!(app.duplicate_report.is_none() && app.repair_preview.is_none());
}

#[test]
fn retained_groups_refuse_changed_missing_linked_and_published_files() {
    let mut bench = Bench::new();
    bench.pair("A", b"aaaa");
    let (changed_keep, _) = bench.pair("B", b"bbbbb");
    let (_, changed_copy) = bench.pair("C", b"cccccc");
    let (gone_keep, gone_copy) = bench.pair("D", b"ddddddd");
    let (_, linked) = bench.pair("E", b"eeeeeeee");
    let (_, published) = bench.pair("F", b"fffffffff");
    let (swap_keep, swap_copy) = bench.pair("G", b"gggggggggg");
    let (_, in_set) = bench.pair("H", b"hhhhhhhhhhh");
    let (_context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    let first = bench.preview(&of_size(&app, 4).unwrap()).unwrap();
    let record = bench.apply(&first, &none).unwrap();
    settle(&mut app, first, record);
    let stale: Vec<_> = (5..=11).map(|size| of_size(&app, size).unwrap()).collect();

    // Previews taken while everything was still true, for the Apply checks.
    let previews: Vec<_> = stale.iter().map(|g| bench.preview(g).unwrap()).collect();
    std::fs::write(&changed_keep, b"BBBBB").unwrap();
    std::fs::write(&changed_copy, b"CCCCCC").unwrap();
    std::fs::remove_file(&gone_keep).unwrap();
    std::os::unix::fs::symlink(&linked, linked.with_file_name("Short.z64")).unwrap();
    let name = in_set.file_name().unwrap().to_str().unwrap();
    std::fs::write(
        in_set.with_file_name("Set.cue"),
        format!("FILE \"{name}\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n"),
    )
    .unwrap();
    let elected = published.clone();
    let publish = move || BTreeSet::from([elected.clone()]);

    for (group, preview) in stale.iter().zip(&previews) {
        let size = group.size_bytes;
        if size == 10 {
            continue;
        }
        let from_retained =
            prove_duplicate_group_now(group, bench.temp.path(), &bench.trusted(), None, &publish);
        assert!(from_retained.is_err(), "size {size} must not be previewed");
        let applied = bench.apply(preview, &publish);
        assert!(applied.is_err(), "size {size} must not be moved");
    }
    for path in [&changed_copy, &gone_copy, &linked, &published, &in_set] {
        assert!(path.is_file(), "{} moved", path.display());
    }

    // Same bytes, but not the file that was previewed.
    let bytes = std::fs::read(&swap_copy).unwrap();
    std::fs::rename(&swap_copy, bench.temp.path().join("aside")).unwrap();
    std::fs::write(&swap_copy, bytes).unwrap();
    let swapped = previews.iter().find(|p| p.group.size_bytes == 10).unwrap();
    let error = bench.apply(swapped, &none).unwrap_err();
    assert!(error.contains("Preview again"), "{error}");
    assert!(swap_keep.is_file() && swap_copy.is_file());
}

#[test]
fn a_refusal_a_disc_set_or_an_unmatched_receipt_drops_every_result() {
    use super::super::quarantine_outcome::tests::partial_failure;
    let mut bench = Bench::new();
    bench.pair("A", b"aaaa");
    bench.pair("B", b"bbbbb");
    let report = bench.report();
    let (context, mut app) = app_with(report.clone(), bench.temp.path().join("i.json"));
    let group = of_size(&app, 4).unwrap();
    let preview = bench.preview(&group).unwrap();
    let record = bench.apply(&preview, &none).unwrap();

    let mut set = preview.clone();
    set.group.multi_file = MultiFileProtection::WholeReleaseDuplicate;
    settle(&mut app, set, record.clone());
    assert!(app.duplicate_report.is_none(), "a disc set");

    app.duplicate_report = Some(report.clone());
    let mut other = preview.clone();
    other.proposals[0].source_path = "/other".into();
    settle(&mut app, other, record.clone());
    assert!(app.duplicate_report.is_none(), "another group's preview");

    app.duplicate_report = Some(report.clone());
    let mut partial = record;
    partial.transaction = partial_failure();
    settle(&mut app, preview.clone(), partial);
    assert!(app.duplicate_report.is_none(), "a partial move");

    app.duplicate_report = Some(report.clone());
    app.repair_preview = Some(preview.clone());
    let (answers, rx) = std::sync::mpsc::channel();
    let (requests, _keep) = std::sync::mpsc::channel();
    app.backend = super::super::backend::Backend::with_channels(requests, rx);
    let id = app
        .activity
        .queue("Applying", Route::Section(Section::History), true);
    app.activity.start(id);
    app.repair_job = Some(id);
    answers
        .send(super::super::backend::Event::Finished {
            id,
            outcome: Err("refused".into()),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.duplicate_report.is_none() && app.repair_preview.is_none());

    // The library now calls one copy an arcade set: refused before any job.
    app.duplicate_report = Some(report);
    app.repair_preview = Some(preview);
    let mut game = bench.games[0].clone();
    game.platform = "Arcade".into();
    let mut library = super::super::library::Library::default();
    library.games.push(game);
    app.library = Arc::new(library);
    let jobs = app.activity.jobs.len();
    app.apply_duplicate_preview();
    assert!(app.repair_job.is_none());
    assert_eq!(app.activity.jobs.len(), jobs);
    assert!(app.duplicate_report.is_none() && app.repair_preview.is_none());
}
