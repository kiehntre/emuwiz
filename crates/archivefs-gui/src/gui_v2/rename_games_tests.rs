use std::path::PathBuf;

use archivefs_core::dat::rename_apply::RenameTransaction;
use archivefs_core::dat::rename_apply::model::{
    EntryState, ObjectIdentity, ObjectKind, TransactionEntry, TransactionState,
};
use archivefs_core::dat::rom_organisation::{
    NEEDS_VERIFICATION_REASON, OrganisationMode, OrganisationPlanEntry, OrganisationStatus,
};
use eframe::egui;

use super::*;
use crate::gui_v2::nav_groups;
use crate::gui_v2::routes::breadcrumb_labels;

fn plan_entry(
    name: &str,
    status: OrganisationStatus,
    reason: Option<&str>,
) -> OrganisationPlanEntry {
    OrganisationPlanEntry {
        source_identity: None,
        catalogue_binding: None,
        disc_set: None,
        source_path: PathBuf::from(format!("/roms/snes/{name}")),
        destination_path: PathBuf::from(format!("/roms/snes/Verified {name}")),
        platform: Some("snes".into()),
        platform_display_name: "SNES".into(),
        platform_source: "Verified DAT".into(),
        slug: None,
        layout_folder: None,
        mode: OrganisationMode::RenameInPlace,
        content_classification: None,
        original_metadata: Default::default(),
        status,
        reason: reason.map(str::to_string),
        deferred_capture: None,
    }
}

/// Two verified rows, one needing review, one destination conflict.
fn previewed_state() -> RomOrganisationPageState {
    let mut state = RomOrganisationPageState::default();
    state.set_mode(OrganisationMode::RenameInPlace);
    state.set_plan_for_test(vec![
        plan_entry("a.sfc", OrganisationStatus::Suggested, None),
        plan_entry("b.sfc", OrganisationStatus::Suggested, None),
        plan_entry(
            "guess.sfc",
            OrganisationStatus::Blocked,
            Some(NEEDS_VERIFICATION_REASON),
        ),
        plan_entry(
            "clash.sfc",
            OrganisationStatus::Conflict,
            Some("Another file has that name."),
        ),
    ]);
    state
}

fn frame(
    ctx: &egui::Context,
    state: &mut RomOrganisationPageState,
    page: &mut RenameGamesUi,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, Option<RenameAction>) {
    let mut action = None;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1200.0, 1100.0),
        )),
        events,
        ..Default::default()
    };
    let platforms = vec![("SNES".to_string(), 3)];
    let output = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            action = show_rename_games(
                ui,
                state,
                page,
                &PageInput {
                    busy: false,
                    platforms: &platforms,
                },
            );
        });
    });
    (output, action)
}

fn text_rect(output: &egui::FullOutput, needle: &str) -> Option<egui::Rect> {
    fn find(shape: &egui::Shape, needle: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == needle => {
                Some(text.galley.rect.translate(text.pos.to_vec2()))
            }
            egui::Shape::Vec(nested) => nested.iter().find_map(|s| find(s, needle)),
            _ => None,
        }
    }
    output.shapes.iter().find_map(|c| find(&c.shape, needle))
}

fn shows(output: &egui::FullOutput, needle: &str) -> bool {
    fn find(shape: &egui::Shape, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.text().contains(needle),
            egui::Shape::Vec(nested) => nested.iter().any(|s| find(s, needle)),
            _ => false,
        }
    }
    output.shapes.iter().any(|c| find(&c.shape, needle))
}

fn click(
    ctx: &egui::Context,
    state: &mut RomOrganisationPageState,
    page: &mut RenameGamesUi,
    label: &str,
) -> Vec<RenameAction> {
    let (output, _) = frame(ctx, state, page, Vec::new());
    let at = text_rect(&output, label)
        .unwrap_or_else(|| panic!("no '{label}' button on the page"))
        .center();
    let mut actions = Vec::new();
    for events in [
        vec![egui::Event::PointerMoved(at)],
        vec![egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        }],
        vec![egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }],
        Vec::new(),
    ] {
        actions.extend(frame(ctx, state, page, events).1);
    }
    actions
}

#[test]
fn rename_games_nav_entry_resolves_to_the_new_page() {
    let entry = nav_groups::ENTRIES
        .iter()
        .find(|entry| entry.id == "rename-games")
        .expect("the sidebar has Rename Games");
    assert_eq!(entry.route(), Some(Route::RenameGames));
    assert_eq!(
        nav_groups::entry_for(&Route::RenameGames).unwrap().id,
        "rename-games"
    );
}

#[test]
fn rename_games_breadcrumb_is_exactly_rename_games() {
    assert_eq!(
        breadcrumb_labels(&Route::RenameGames, None),
        ["Your Collection", "Rename Games"]
    );
}

#[test]
fn rename_games_groups_verified_review_and_cannot_with_verified_selected() {
    let ctx = egui::Context::default();
    let mut state = previewed_state();
    let mut page = RenameGamesUi::default();
    let (output, _) = frame(&ctx, &mut state, &mut page, Vec::new());
    assert!(shows(&output, "Rename Games"));
    assert!(shows(&output, "Verified: 2"));
    assert!(shows(&output, "Needs review: 1"));
    assert!(shows(&output, "Can't rename (1)"));
    assert!(!shows(&output, "Quick Rename"), "old page text is gone");
    assert_eq!(page.shown.verified, 2);
    assert_eq!(page.shown.review, 1);
    assert_eq!(
        page.shown.cannot, 0,
        "the can't-rename group starts collapsed"
    );
    // Only the verified rows have a checkbox, and both start ticked.
    assert_eq!(page.shown.checkboxes, 2);
    assert_eq!(state.rename_selected_count(), 2);
    // A review row can never be ticked.
    state.rename_set_selected("/roms/snes/guess.sfc", true);
    state.rename_set_selected("/roms/snes/clash.sfc", true);
    assert_eq!(state.rename_selected_count(), 2);
    assert!(!state.rename_is_selected("/roms/snes/guess.sfc"));
    let rows = state.rename_rows();
    let guess = rows.iter().find(|r| r.current == "guess.sfc").unwrap();
    assert!(!guess.selectable && guess.reason.is_some());
}

#[test]
fn rename_games_apply_emits_apply_only_for_selected_verified_rows() {
    let ctx = egui::Context::default();
    let mut state = previewed_state();
    let mut page = RenameGamesUi::default();
    state.rename_set_selected("/roms/snes/b.sfc", false);
    assert_eq!(state.rename_selected_count(), 1);
    // The first click only opens the confirmation: nothing applies yet.
    let actions = click(&ctx, &mut state, &mut page, "Apply selected changes (1)");
    assert!(!actions.contains(&RenameAction::Apply));
    assert_eq!(state.rename_pending_apply(), Some(1));
    let actions = click(&ctx, &mut state, &mut page, "Confirm rename");
    assert_eq!(actions, vec![RenameAction::Apply]);
    assert!(state.rename_is_selected("/roms/snes/a.sfc"));
    assert!(!state.rename_is_selected("/roms/snes/b.sfc"));
    assert!(!state.rename_is_selected("/roms/snes/guess.sfc"));
}

#[test]
fn rename_games_select_all_works_from_nothing_selected() {
    let ctx = egui::Context::default();
    let mut state = previewed_state();
    let mut page = RenameGamesUi::default();
    click(&ctx, &mut state, &mut page, "Select none");
    assert_eq!(state.rename_selected_count(), 0);
    // Apply waits for a selection, Select all does not.
    click(&ctx, &mut state, &mut page, "Select all");
    assert_eq!(state.rename_selected_count(), 2, "both verified rows");
}

#[test]
fn rename_games_bulk_select_writes_the_approvals_once() {
    let mut state = previewed_state();
    let before = state.approval_writes;
    state.rename_select_all(false);
    assert_eq!(state.rename_selected_count(), 0);
    assert_eq!(state.approval_writes - before, 1, "Select none: one write");
    state.rename_select_all(true);
    assert_eq!(state.rename_selected_count(), 2);
    assert_eq!(state.approval_writes - before, 2, "Select all: one more");
    // Nothing changed, nothing written.
    state.rename_select_all(true);
    assert_eq!(state.approval_writes - before, 2);
}

fn applied_transaction() -> RenameTransaction {
    let entry = |name: &str, renamed: &str| TransactionEntry {
        source_path: PathBuf::from(format!("/roms/snes/{name}")),
        destination_path: PathBuf::from(format!("/roms/snes/{renamed}")),
        original_basename: name.into(),
        proposed_basename: renamed.into(),
        identity: ObjectIdentity {
            size_bytes: 1,
            modified_unix: 1,
            kind: ObjectKind::RegularFile,
            ino: 1,
            dev: 1,
            freshness: None,
        },
        operation: Default::default(),
        preflight_passed: true,
        preflight_failures: Vec::new(),
        state: EntryState::Applied,
        failure_reason: None,
        applied_at_unix: Some(1),
        rolled_back_at_unix: None,
        unknown: Default::default(),
    };
    RenameTransaction {
        transaction_id: "1795351772-9".into(),
        plan_generation: 3,
        classifier_version: None,
        created_at_unix: 0,
        source_scan_root: "/roms".into(),
        state: TransactionState::Applied,
        entries: vec![entry("a.sfc", "Alpha (USA).sfc")],
        created_directories: Vec::new(),
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: Default::default(),
    }
}

#[test]
fn rename_games_success_card_offers_undo_which_emits_rollback() {
    let ctx = egui::Context::default();
    let mut state = RomOrganisationPageState::default();
    state.set_mode(OrganisationMode::RenameInPlace);
    state.hold_applied_for_test(applied_transaction(), "Renamed 1 file.");
    let mut page = RenameGamesUi::default();
    let (output, _) = frame(&ctx, &mut state, &mut page, Vec::new());
    assert!(shows(&output, "Renamed 1 file."));
    assert!(shows(&output, "Undo"));
    assert_eq!(
        click(&ctx, &mut state, &mut page, "Undo"),
        vec![RenameAction::Undo]
    );
}

#[test]
fn rename_games_library_context_actions_set_scope_and_route_to_the_page() {
    let ctx = egui::Context::default();
    let mut app = crate::gui_v2::tests::fixture(&ctx);
    app.library = std::sync::Arc::new(crate::gui_v2::library::Library::new(vec![
        crate::gui_v2::tests::archive(1, "Alpha", Some("SNES")),
        crate::gui_v2::tests::archive(2, "Beta", Some("SNES")),
    ]));
    app.rename_from_game(2);
    assert_eq!(app.router.current, Route::RenameGames);
    assert!(app.rename_games.auto_preview);
    match app.canonical_organisation.scope() {
        Some(OrganisationScope::Games { games, .. }) => {
            assert_eq!(games.len(), 1);
            assert_eq!(games[0].archive_id, 2);
        }
        other => panic!("expected a one-game scope, got {other:?}"),
    }
    app.go(Route::BrowsePlay);
    app.rename_from_platform("SNES");
    assert_eq!(app.router.current, Route::RenameGames);
    match app.canonical_organisation.scope() {
        Some(OrganisationScope::Platforms { names, games }) => {
            assert!(names.contains("SNES"));
            assert_eq!(games.len(), 2);
        }
        other => panic!("expected a platform scope, got {other:?}"),
    }
}

/// At 150% scale every "Needs review" row is drawn on the page, not squeezed
/// into a strip of its own.
#[test]
fn the_needs_review_list_is_not_clipped_to_a_strip_at_150_percent() {
    let ctx = egui::Context::default();
    ctx.set_zoom_factor(1.5);
    let mut state = RomOrganisationPageState::default();
    state.set_mode(OrganisationMode::RenameInPlace);
    state.set_plan_for_test(vec![
        plan_entry("a.sfc", OrganisationStatus::Suggested, None),
        plan_entry(
            "g1.sfc",
            OrganisationStatus::Blocked,
            Some(NEEDS_VERIFICATION_REASON),
        ),
        plan_entry(
            "g2.sfc",
            OrganisationStatus::Blocked,
            Some(NEEDS_VERIFICATION_REASON),
        ),
        plan_entry(
            "g3.sfc",
            OrganisationStatus::Blocked,
            Some(NEEDS_VERIFICATION_REASON),
        ),
        plan_entry(
            "g4.sfc",
            OrganisationStatus::Blocked,
            Some(NEEDS_VERIFICATION_REASON),
        ),
    ]);
    let mut page = RenameGamesUi::default();
    frame(&ctx, &mut state, &mut page, vec![]);
    let (output, _) = frame(&ctx, &mut state, &mut page, vec![]);
    for name in ["g1.sfc", "g2.sfc", "g3.sfc", "g4.sfc"] {
        assert!(shows(&output, name), "{name} is not drawn");
    }
    assert_eq!(page.shown.review, 4);
}
