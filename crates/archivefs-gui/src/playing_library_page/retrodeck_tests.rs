use super::*;

#[test]
fn retrodeck_campaign_undo_survives_discarded_preview() {
    let fixture = Fixture::new("retrodeck-campaign-durable-undo");
    let (mut state, original, _) = preview_a_single_election(&fixture);
    state.dat_platform_identity = Some(DatPlatformIdentity::Resolved {
        platform: "PSX".into(),
        machine_key: None,
        confidence: DatPlatformConfidence::Strong,
        evidence: vec![],
    });
    install_retrodeck_projection(
        &mut state,
        &fixture,
        RetroDeckVisibility::verified_same_path_bind(
            fixture.path("roms"),
            fixture.path("retrodeck-destination"),
        )
        .unwrap(),
    );
    let gamelist = state
        .retrodeck_projection
        .as_ref()
        .unwrap()
        .es_de_publication
        .gamelist_path
        .clone();
    let before = std::fs::read(&gamelist).unwrap();
    state.request_retrodeck_apply();
    confirm_retrodeck(&mut state);
    assert!(
        state.retrodeck_error.is_none(),
        "{:?}",
        state.retrodeck_error
    );
    state.retrodeck_projection = None;
    state.rollback_retrodeck();
    assert_eq!(
        std::fs::read(&gamelist).unwrap(),
        before,
        "Undo must restore metadata without relying on a mutable preview"
    );
    assert_eq!(std::fs::read(original).unwrap(), b"test");
}

#[test]
fn retrodeck_campaign_genuine_preview_block_confirmation_completion_uptodate_and_restart_recovery()
{
    use archivefs_core::launch::es_de_publish::operation::Phase;
    let fixture = Fixture::new("retrodeck-campaign-gui-states");
    let (mut state, source) = reviewed_profile_fixture(&fixture, true);
    let ctx = egui::Context::default();
    let (_, action) = campaign_click(&ctx, &mut state, "Preview RetroDECK Library");
    assert!(matches!(
        action,
        Some(PlayingLibraryPageAction::PreviewRetroDeck)
    ));
    state.preview_retrodeck();
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(&output, "Output profile preview"));
    assert!(rendered_text_contains(&output, "RetroDECK"));
    state.retrodeck_visibility_verified = false;
    state.preview_retrodeck();
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(&output, "Apply is blocked"));
    state.request_retrodeck_apply();
    confirm_retrodeck(&mut state);
    assert!(state.retrodeck_applied.is_none());
    state.retrodeck_visibility_verified = true;
    state.preview_retrodeck();
    let gamelist = state
        .retrodeck_projection
        .as_ref()
        .unwrap()
        .es_de_publication
        .gamelist_path
        .clone();
    let original_xml = std::fs::read(&gamelist).unwrap();
    let (_, action) = campaign_click(&ctx, &mut state, "Apply output profile");
    assert!(matches!(
        action,
        Some(PlayingLibraryPageAction::RequestApply)
    ));
    state.request_retrodeck_apply();
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(&output, "Confirm"));
    assert_eq!(std::fs::read(&gamelist).unwrap(), original_xml);
    let (_, action) = campaign_click(&ctx, &mut state, "Confirm");
    assert!(matches!(
        action,
        Some(PlayingLibraryPageAction::ConfirmApply)
    ));
    confirm_retrodeck(&mut state);
    assert_eq!(
        state.retrodeck_phase,
        Some(Phase::Completed),
        "{:?}",
        state.retrodeck_error
    );
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(&output, "RetroDECK library created"));
    let once = std::fs::read(&gamelist).unwrap();
    state.preview_retrodeck();
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(&output, "already up to date"));
    assert_eq!(std::fs::read(&gamelist).unwrap(), once);
    // A fresh controller obtains its operation from durable disk receipts,
    // with no projection, profile, plan, source draft or application database.
    let mut restart = PlayingLibraryPageState::with_journal_dir(state.journal_dir.clone());
    restart.destination = PlayingLibraryDestination::RetroDeck;
    restart.rediscover_retrodeck_operations();
    assert_eq!(restart.retrodeck_operations.len(), 1);
    let id = restart.retrodeck_operations[0]
        .transaction
        .transaction_id
        .clone();
    let label = format!("{id} · Completed");
    let (_, action) = campaign_click(&ctx, &mut restart, &label);
    assert!(action.is_none());
    assert_eq!(restart.retrodeck_phase, Some(Phase::Completed));
    // Undo previews first, then runs from the preview's own button.
    let (_, action) = campaign_click(&ctx, &mut restart, "Roll back RetroDECK Library");
    assert!(matches!(
        action,
        Some(PlayingLibraryPageAction::RequestUndo(UndoTarget::RetroDeck))
    ));
    restart.preview_undo_now(UndoTarget::RetroDeck);
    let (_, action) = campaign_click(&ctx, &mut restart, "Undo now");
    assert!(matches!(
        action,
        Some(PlayingLibraryPageAction::RollbackRetroDeck)
    ));
    restart.rollback_retrodeck();
    let (output, _) = render(&ctx, &mut restart, campaign_input());
    assert!(rendered_text_contains(
        &output,
        "RetroDECK library rolled back"
    ));
    assert_eq!(std::fs::read(&gamelist).unwrap(), original_xml);
    assert_eq!(std::fs::read(source).unwrap(), b"test");
}

// Owner 2026-12-04: a list ES-DE changed after publication no longer stops
// Undo. EmuWiz removes only what it added and nobody changed, keeps every
// link the list still points at, and says so. (Replaces the earlier
// "changed XML keeps recovery available" test, whose refusal the owner's
// rule supersedes; recovery rendering stays covered by the interrupted and
// changed-output tests.)
// An incomplete RetroDECK list (review of 2ce54fa1) is never changed and
// never read as an inventory: every link stays, its bytes are untouched and
// the receipt stays listed. Owner 2026-12-05: that is a pending Undo, said
// as such, not a failure; nobody has to delete the list, and once it is
// whole again Undo finishes.
#[test]
fn retrodeck_campaign_incomplete_list_keeps_links_and_undo_stays_available() {
    use archivefs_core::launch::es_de_publish::operation::Phase;
    let fixture = Fixture::new("retrodeck-campaign-unreadable-list");
    let (mut state, source) = reviewed_profile_fixture(&fixture, true);
    apply_reviewed_profile(&mut state, true);
    let gamelist = state
        .retrodeck_projection
        .as_ref()
        .unwrap()
        .es_de_publication
        .gamelist_path
        .clone();
    let published = std::fs::read(&gamelist).unwrap();
    std::fs::write(&gamelist, "<gameList><game>").unwrap();
    state.preview_undo_now(UndoTarget::RetroDeck);
    let preview = state
        .undo_review(UndoTarget::RetroDeck)
        .and_then(|review| review.ready_text())
        .unwrap()
        .as_ref()
        .expect("a preview that says what is kept")
        .clone();
    assert!(
        preview.contains("will be left exactly as it is"),
        "{preview}"
    );
    assert!(preview.contains("could not be checked"), "{preview}");
    state.rollback_retrodeck();
    assert_eq!(state.retrodeck_phase, Some(Phase::Completed));
    assert_eq!(std::fs::read(&gamelist).unwrap(), b"<gameList><game>");
    assert!(
        state
            .retrodeck_applied
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .all(|entry| entry.destination_path.is_symlink())
    );
    assert_eq!(state.retrodeck_operations.len(), 1);
    let ctx = egui::Context::default();
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(&output, "not undone yet"));
    assert!(rendered_text_contains(
        &output,
        "Roll back RetroDECK Library"
    ));
    assert_eq!(std::fs::read(&source).unwrap(), b"test");

    // Whole again: Undo finishes.
    std::fs::write(&gamelist, &published).unwrap();
    state.rollback_retrodeck();
    assert_eq!(state.retrodeck_phase, Some(Phase::Restored));
    assert_eq!(std::fs::read(&source).unwrap(), b"test");
}

#[test]
fn retrodeck_campaign_list_rewritten_without_its_entry_is_undone_and_left_as_is() {
    use archivefs_core::launch::es_de_publish::operation::Phase;
    let fixture = Fixture::new("retrodeck-campaign-rewritten-list");
    let (mut state, source) = reviewed_profile_fixture(&fixture, true);
    apply_reviewed_profile(&mut state, true);
    assert_eq!(state.retrodeck_phase, Some(Phase::Completed));
    let gamelist = state
        .retrodeck_projection
        .as_ref()
        .unwrap()
        .es_de_publication
        .gamelist_path
        .clone();
    let edited = "<gameList><!-- independent external edit --></gameList>";
    std::fs::write(&gamelist, edited).unwrap();
    state.rollback_retrodeck();
    assert_eq!(state.retrodeck_phase, Some(Phase::Restored));
    assert!(
        state.retrodeck_error.is_none(),
        "{:?}",
        state.retrodeck_error
    );
    assert!(
        state
            .esde_undo_summary()
            .unwrap()
            .contains("only what EmuWiz added was taken out")
    );
    assert_eq!(std::fs::read_to_string(&gamelist).unwrap(), edited);
    assert!(
        state
            .retrodeck_applied
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .all(|entry| std::fs::symlink_metadata(&entry.destination_path).is_err())
    );
    let ctx = egui::Context::default();
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(
        &output,
        "RetroDECK library rolled back"
    ));
    assert!(!rendered_text_contains(
        &output,
        "RetroDECK recovery required"
    ));
    assert_eq!(std::fs::read(source).unwrap(), b"test");
}

#[test]
fn retrodeck_campaign_entry_es_de_changed_is_kept_with_its_link() {
    use archivefs_core::launch::es_de_publish::operation::Phase;
    let fixture = Fixture::new("retrodeck-campaign-played-entry");
    let (mut state, source) = reviewed_profile_fixture(&fixture, true);
    apply_reviewed_profile(&mut state, true);
    let gamelist = state
        .retrodeck_projection
        .as_ref()
        .unwrap()
        .es_de_publication
        .gamelist_path
        .clone();
    let published = std::fs::read_to_string(&gamelist).unwrap();
    let name_end = published.rfind("</name>").unwrap() + "</name>".len();
    let mut played = published.clone();
    played.insert_str(name_end, "<playcount>1</playcount>");
    std::fs::write(&gamelist, &played).unwrap();
    let id = state.retrodeck_selected_id.clone().unwrap();

    // Through History's own entry point.
    state.select_retrodeck_receipt(&id);
    state.rollback_retrodeck();

    assert_eq!(state.retrodeck_phase, Some(Phase::Completed));
    assert!(
        state.retrodeck_error.is_none(),
        "{:?}",
        state.retrodeck_error
    );
    let summary = state.esde_undo_summary().unwrap().to_string();
    assert!(
        summary.contains("kept because ES-DE still lists"),
        "{summary}"
    );
    assert_eq!(std::fs::read_to_string(&gamelist).unwrap(), played);
    assert!(
        state
            .retrodeck_applied
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .all(|entry| entry.destination_path.is_symlink())
    );
    let ctx = egui::Context::default();
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(
        &output,
        "RetroDECK library not undone yet: every link was kept."
    ));
    assert_eq!(std::fs::read(source).unwrap(), b"test");
}

#[test]
fn retrodeck_campaign_interrupted_native_apply_renders_recovery_and_restores_after_restart() {
    use archivefs_core::launch::es_de_publish::operation::{self, Phase};
    let fixture = Fixture::new("retrodeck-campaign-native-interruption");
    let (mut state, source) = reviewed_profile_fixture(&fixture, true);
    let gamelist = state
        .retrodeck_projection
        .as_ref()
        .unwrap()
        .es_de_publication
        .gamelist_path
        .clone();
    let before = std::fs::read(&gamelist).unwrap();
    operation::set_test_fault(Some("before_completion"));
    apply_reviewed_profile(&mut state, true);
    operation::set_test_fault(None);
    assert_eq!(state.retrodeck_phase, Some(Phase::MetadataPublishing));
    let ctx = egui::Context::default();
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(
        &output,
        "RetroDECK recovery required"
    ));
    assert!(!rendered_text_contains(
        &output,
        "links and game list committed"
    ));
    let mut restarted = PlayingLibraryPageState::with_journal_dir(state.journal_dir.clone());
    restarted.destination = PlayingLibraryDestination::RetroDeck;
    restarted.rediscover_retrodeck_operations();
    let label = format!(
        "{} · MetadataPublishing",
        restarted.retrodeck_operations[0].transaction.transaction_id
    );
    campaign_click(&ctx, &mut restarted, &label);
    let (_, action) = campaign_click(&ctx, &mut restarted, "Recover RetroDECK Library");
    assert!(matches!(
        action,
        Some(PlayingLibraryPageAction::RollbackRetroDeck)
    ));
    restarted.rollback_retrodeck();
    assert_eq!(restarted.retrodeck_phase, Some(Phase::Restored));
    assert_eq!(std::fs::read(&gamelist).unwrap(), before);
    assert_eq!(std::fs::read(source).unwrap(), b"test");
}

#[test]
fn retrodeck_campaign_post_link_failure_renders_rolled_back_and_preserves_xml() {
    use archivefs_core::launch::es_de_publish::operation::{self, Phase};
    let fixture = Fixture::new("retrodeck-campaign-post-link-failure");
    let (mut state, source) = reviewed_profile_fixture(&fixture, true);
    let projection = state.retrodeck_projection.as_ref().unwrap().clone();
    let before = std::fs::read(&projection.es_de_publication.gamelist_path).unwrap();
    operation::set_test_fault(Some("before_metadata"));
    apply_reviewed_profile(&mut state, true);
    operation::set_test_fault(None);
    assert_eq!(
        state.retrodeck_phase,
        Some(Phase::Restored),
        "{:?}",
        state.retrodeck_error
    );
    assert!(state.retrodeck_error.is_some());
    for op in &projection.playing_library_plan.operations {
        assert!(!op.destination_path.exists());
    }
    assert_eq!(
        std::fs::read(&projection.es_de_publication.gamelist_path).unwrap(),
        before
    );
    assert_eq!(std::fs::read(source).unwrap(), b"test");
    let ctx = egui::Context::default();
    let (output, _) = render(&ctx, &mut state, campaign_input());
    assert!(rendered_text_contains(
        &output,
        "RetroDECK library rolled back"
    ));
    assert!(rendered_text_contains(&output, "injected before_metadata"));
    assert!(!rendered_text_contains(
        &output,
        "links and game list committed"
    ));
}

fn campaign_input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1024.0, 3600.0),
        )),
        ..Default::default()
    }
}
fn campaign_click(
    ctx: &egui::Context,
    state: &mut PlayingLibraryPageState,
    label: &str,
) -> (egui::FullOutput, Option<PlayingLibraryPageAction>) {
    let (output, _) = render(ctx, state, campaign_input());
    let pos = find_exact_text_center(&output, label)
        .unwrap_or_else(|| panic!("missing genuine widget {label}"));
    let mut input = campaign_input();
    input.events = click_event(pos);
    let (_, action) = render(ctx, state, input);
    let (settled, _) = render(ctx, state, campaign_input());
    (settled, action)
}

#[test]
fn retrodeck_campaign_changed_output_refuses_combined_undo_without_touching_foreign_file() {
    use archivefs_core::launch::es_de_publish::operation::Phase;
    let fixture = Fixture::new("retrodeck-campaign-foreign-output");
    let (mut state, source) = reviewed_profile_fixture(&fixture, true);
    apply_reviewed_profile(&mut state, true);
    let output = state.retrodeck_projection.as_ref().unwrap().games[0]
        .launcher
        .destination_path
        .clone();
    std::fs::rename(&output, fixture.path("saved-owned-link")).unwrap();
    std::fs::write(&output, b"foreign output").unwrap();
    state.rollback_retrodeck();
    assert_eq!(state.retrodeck_phase, Some(Phase::RecoveryRequired));
    assert!(state.retrodeck_error.is_some());
    assert_eq!(std::fs::read(output).unwrap(), b"foreign output");
    assert_eq!(std::fs::read(source).unwrap(), b"test");
    let (frame, _) = render(&egui::Context::default(), &mut state, campaign_input());
    assert!(rendered_text_contains(
        &frame,
        "RetroDECK recovery required"
    ));
    assert!(!rendered_text_contains(
        &frame,
        "links and game list committed"
    ));
}
