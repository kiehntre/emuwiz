//! "Rename Games": the one simplified rename page. Choose games or a
//! platform, see current name -> verified name side by side, apply the
//! verified ones and Undo. It is a thin view over the existing verified
//! Rename engine (`RomOrganisationPageState`: preview, Apply and rollback all
//! run as `Command::CanonicalOrganisation` on the shared worker). This page
//! never plans, reads or renames a file itself, and never calls
//! `generate_plan` in a frame; names that are only hints stay unticked.
use std::collections::BTreeSet;

use eframe::egui;

use super::App;
use super::routes::{Route, Section};
use crate::rom_organisation_page::RomOrganisationPageState;
use crate::rom_organisation_page::rename_view::RenameRow;
use crate::rom_organisation_page::scope::{OrganisationScope, RenameGroup};
use crate::ui::{components as widgets, theme};

/// What the page asks the app to do. Every file change goes through the
/// existing organisation jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RenameAction {
    Preview,
    Apply,
    Undo,
    ChoosePlatform(String),
    OpenQuickRename,
    OpenDatManagement,
    OpenAdvancedRename,
    OpenHistory,
}

/// Session-only page state (nothing here is saved).
#[derive(Default)]
pub(super) struct RenameGamesUi {
    /// Set when the page is opened for a chosen scope: the next frame asks for
    /// one preview (a worker job), then clears this.
    pub auto_preview: bool,
    rows_key: Option<(u64, u64, usize)>,
    rows: Vec<RenameRow>,
    platform_choice: String,
    /// Rows drawn per group in the last frame (for tests and nothing else).
    pub shown: ShownSummary,
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(super) struct ShownSummary {
    pub verified: usize,
    pub review: usize,
    pub cannot: usize,
    pub already_correct: usize,
    pub checkboxes: usize,
}

pub(super) struct PageInput<'a> {
    pub busy: bool,
    pub platforms: &'a [(String, usize)],
}

const ROW_HEIGHT: f32 = 24.0;
const LIST_HEIGHT: f32 = 260.0;

pub(super) fn show_rename_games(
    ui: &mut egui::Ui,
    state: &mut RomOrganisationPageState,
    page: &mut RenameGamesUi,
    input: &PageInput<'_>,
) -> Option<RenameAction> {
    let mut action = None;
    page.shown = ShownSummary::default();
    widgets::page_header_with_icon(
        ui,
        crate::ui::icons::ORGANISE,
        "Rename Games",
        "Give your games their verified names. Nothing changes until you apply, and you can undo it.",
    );

    scope_card(ui, state, page, input, &mut action);

    if let Some(error) = state.error() {
        widgets::banner(ui, "Not applied", error, widgets::StatusTone::Blocked);
        ui.add_space(theme::SECTION_GAP);
    }
    outcome_card(ui, state, input.busy, &mut action);

    if state.rename_has_plan() {
        let key = state.rename_plan_key();
        if page.rows_key != key {
            page.rows = state.rename_rows();
            page.rows_key = key;
        }
        let rows = std::mem::take(&mut page.rows);
        preview_groups(ui, state, page, &rows, input.busy, &mut action);
        page.rows = rows;
    } else if input.busy {
        ui.label("Checking names. You can leave this page; it keeps going.");
    } else if state.scope().is_some() && state.applied().is_none() {
        ui.label("Press Check names to see what would change.");
    }

    ui.add_space(theme::SECTION_GAP);
    widgets::collapsible_section(ui, "rename-games-advanced", "Advanced", false, |ui| {
        ui.label(
            "DAT management and naming policy live here. The older rename views are unchanged.",
        );
        ui.horizontal_wrapped(|ui| {
            for (label, next) in [
                ("DAT management", RenameAction::OpenDatManagement),
                (
                    "Naming policy and full rename options",
                    RenameAction::OpenAdvancedRename,
                ),
                ("Quick Rename (older view)", RenameAction::OpenQuickRename),
                ("Undo history", RenameAction::OpenHistory),
            ] {
                if widgets::action_button(ui, label, widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    action = Some(next);
                }
            }
        });
    });
    action
}

fn scope_card(
    ui: &mut egui::Ui,
    state: &RomOrganisationPageState,
    page: &mut RenameGamesUi,
    input: &PageInput<'_>,
    action: &mut Option<RenameAction>,
) {
    widgets::card(ui, |ui| {
        match state.scope() {
            Some(scope) => widgets::status_badge(
                ui,
                format!("Renaming {}", scope.label()),
                widgets::StatusTone::Info,
            ),
            None => widgets::status_badge(
                ui,
                "Choose games or a platform",
                widgets::StatusTone::Pending,
            ),
        }
        ui.label(
            egui::RichText::new(
                "Select games in the Library and choose Rename, or pick a platform here.",
            )
            .color(theme::muted(ui)),
        );
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("rename-games-platform")
                .selected_text(if page.platform_choice.is_empty() {
                    "Choose a platform".to_string()
                } else {
                    page.platform_choice.clone()
                })
                .show_ui(ui, |ui| {
                    for (name, count) in input.platforms {
                        ui.selectable_value(
                            &mut page.platform_choice,
                            name.clone(),
                            format!("{name} ({count})"),
                        );
                    }
                });
            if widgets::action_button(
                ui,
                "Use this platform",
                widgets::ActionStyle::Secondary,
                !input.busy && !page.platform_choice.is_empty(),
            )
            .clicked()
            {
                *action = Some(RenameAction::ChoosePlatform(page.platform_choice.clone()));
            }
            if widgets::action_button(
                ui,
                "Check names",
                widgets::ActionStyle::Primary,
                !input.busy && state.scope().is_some(),
            )
            .clicked()
            {
                *action = Some(RenameAction::Preview);
            }
        });
        ui.label(
            egui::RichText::new(
                "Names come from each game's saved, verified catalogue match. Guesses are never used.",
            )
            .color(theme::muted(ui)),
        );
    });
    ui.add_space(theme::SECTION_GAP);
}

/// After an Apply: what happened, and the Undo for it.
fn outcome_card(
    ui: &mut egui::Ui,
    state: &RomOrganisationPageState,
    busy: bool,
    action: &mut Option<RenameAction>,
) {
    // An Undo handle opened from History has no message of its own.
    if state.result_message().is_none() && !state.rename_undo_offered() {
        return;
    }
    let message = state
        .result_message()
        .unwrap_or("The last rename can still be undone.");
    let complete = state.result_message().is_none() || state.result_complete();
    widgets::card(ui, |ui| {
        widgets::banner(
            ui,
            if complete { "Done" } else { "Not finished" },
            message,
            if complete {
                widgets::StatusTone::Success
            } else {
                widgets::StatusTone::Pending
            },
        );
        if state.rename_undo_offered() {
            ui.horizontal(|ui| {
                if widgets::action_button(ui, "Undo", widgets::ActionStyle::Undo, !busy).clicked() {
                    *action = Some(RenameAction::Undo);
                }
                ui.label("Puts every file back to its old name.");
            });
        } else if let Some(problem) = state.rename_undo_problem() {
            ui.label(problem);
        }
    });
    ui.add_space(theme::SECTION_GAP);
}

fn name_columns(ui: &mut egui::Ui, row: &RenameRow, lead: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        lead(ui);
        let width = ((ui.available_width() - 40.0) / 2.0).max(80.0);
        ui.add_sized(
            [width, ROW_HEIGHT],
            egui::Label::new(&row.current).truncate(),
        );
        ui.label("\u{2192}");
        if row.reason.is_none() {
            ui.add_sized(
                [width, ROW_HEIGHT],
                egui::Label::new(egui::RichText::new(&row.proposed).strong()).truncate(),
            );
        } else if let Some(reason) = &row.reason {
            ui.add_sized(
                [width, ROW_HEIGHT],
                egui::Label::new(egui::RichText::new(reason).color(theme::muted(ui))).truncate(),
            )
            .on_hover_text(reason);
        }
    });
}

fn preview_groups(
    ui: &mut egui::Ui,
    state: &mut RomOrganisationPageState,
    page: &mut RenameGamesUi,
    rows: &[RenameRow],
    busy: bool,
    action: &mut Option<RenameAction>,
) {
    let in_group = |groups: &[RenameGroup]| -> Vec<&RenameRow> {
        rows.iter()
            .filter(|row| groups.contains(&row.group))
            .collect()
    };
    let verified = in_group(&[RenameGroup::Ready]);
    let review = in_group(&[
        RenameGroup::NeedsVerification,
        RenameGroup::NoCatalogueMatch,
    ]);
    let cannot = in_group(&[RenameGroup::Conflict, RenameGroup::Blocked]);
    let already = in_group(&[RenameGroup::AlreadyCorrect]).len();
    page.shown.already_correct = already;

    // Verified matches.
    widgets::card(ui, |ui| {
        widgets::status_badge(
            ui,
            format!("Verified: {}", verified.len()),
            widgets::StatusTone::Success,
        );
        if verified.is_empty() {
            ui.label("No verified renames are ready.");
        } else {
            ui.horizontal(|ui| {
                if ui.small_button("Select all").clicked() {
                    state.rename_select_all(true);
                }
                if ui.small_button("Select none").clicked() {
                    state.rename_select_all(false);
                }
            });
            egui::ScrollArea::vertical()
                .id_salt("rename-games-verified")
                .max_height(LIST_HEIGHT)
                .show_rows(ui, ROW_HEIGHT, verified.len(), |ui, range| {
                    for row in &verified[range] {
                        ui.push_id(&row.source, |ui| {
                            let mut on = state.rename_is_selected(&row.source);
                            name_columns(ui, row, |ui| {
                                if ui.checkbox(&mut on, "").changed() {
                                    state.rename_set_selected(&row.source, on);
                                }
                            });
                        });
                    }
                });
            // Rows drawn are a window of the list; count what exists.
            page.shown.verified = verified.len();
            page.shown.checkboxes = verified.len();
        }
        let count = state.rename_selected_count();
        let incomplete = state.rename_preview_incomplete();
        ui.horizontal(|ui| {
            if widgets::action_button(
                ui,
                format!("Apply selected changes ({count})"),
                widgets::ActionStyle::Primary,
                count > 0 && !busy && !incomplete,
            )
            .clicked()
            {
                state.rename_request_apply();
            }
            if incomplete {
                ui.label("Some files could not be read, so applying is switched off.");
            }
        });
        apply_confirmation(ui, state, busy, action);
    });
    ui.add_space(theme::SECTION_GAP);

    // Needs review: shown, never applied.
    if !review.is_empty() {
        widgets::card(ui, |ui| {
            widgets::status_badge(
                ui,
                format!("Needs review: {}", review.len()),
                widgets::StatusTone::Pending,
            );
            ui.label("These are not renamed. Check them first to get a verified name.");
            page.shown.review = review.len();
            read_only_list(ui, "rename-games-review", &review);
        });
        ui.add_space(theme::SECTION_GAP);
    }
    if !cannot.is_empty() {
        page.shown.cannot = cannot.len();
        widgets::collapsible_section(
            ui,
            "rename-games-cannot",
            &format!("Can't rename ({})", cannot.len()),
            false,
            |ui| read_only_list(ui, "rename-games-cannot-list", &cannot),
        );
    }
    if already > 0 {
        ui.label(format!(
            "{already} game{} already {} the right name.",
            if already == 1 { "" } else { "s" },
            if already == 1 { "has" } else { "have" }
        ));
    }
}

fn read_only_list(ui: &mut egui::Ui, id: &str, rows: &[&RenameRow]) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(LIST_HEIGHT)
        .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
            for row in &rows[range] {
                ui.push_id(&row.source, |ui| name_columns(ui, row, |_| {}));
            }
        });
}

fn apply_confirmation(
    ui: &mut egui::Ui,
    state: &mut RomOrganisationPageState,
    busy: bool,
    action: &mut Option<RenameAction>,
) {
    let Some(count) = state.rename_pending_apply() else {
        return;
    };
    ui.separator();
    ui.label(
        egui::RichText::new(format!(
            "Rename {count} file{}? Only the names change, and Undo stays available.",
            if count == 1 { "" } else { "s" }
        ))
        .strong(),
    );
    if let Some(phrase) = state.rename_confirm_phrase(count) {
        ui.label(
            egui::RichText::new(format!("Type '{phrase}' to confirm:")).color(theme::muted(ui)),
        );
        ui.text_edit_singleline(state.rename_confirm_text_mut());
    }
    ui.horizontal(|ui| {
        if widgets::action_button(
            ui,
            "Confirm rename",
            widgets::ActionStyle::Primary,
            !busy && count > 0 && state.rename_may_confirm(count),
        )
        .clicked()
        {
            state.rename_cancel_apply();
            *action = Some(RenameAction::Apply);
        }
        if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Secondary, true).clicked() {
            state.rename_cancel_apply();
        }
    });
}

impl App {
    /// The "Rename Games" page body. Reaches the worker only through
    /// `start_canonical_organisation_job`.
    pub(super) fn rename_games(&mut self, ui: &mut egui::Ui) {
        self.organisation_job_card(ui);
        self.invalidate_changed_canonical_organisation_plan();
        // Keep the engine in verified Rename mode (never while a job runs).
        if self.canonical_organisation_job.is_none() {
            self.canonical_organisation.ensure_mode(
                archivefs_core::dat::rom_organisation::OrganisationMode::RenameInPlace,
            );
        }
        let busy = self.canonical_organisation_job.is_some();
        let mut platforms: Vec<(String, usize)> = self
            .library
            .platforms
            .iter()
            .map(|(name, count)| (name.clone(), *count))
            .collect();
        platforms.sort_by(|a, b| a.0.cmp(&b.0));
        let mut action = {
            let input = PageInput {
                busy,
                platforms: &platforms,
            };
            show_rename_games(
                ui,
                &mut self.canonical_organisation,
                &mut self.rename_games,
                &input,
            )
        };
        if action.is_none() && self.rename_games.auto_preview && !busy {
            self.rename_games.auto_preview = false;
            action = Some(RenameAction::Preview);
        }
        if let Some(action) = action {
            self.rename_games_act(action);
        }
    }

    pub(super) fn rename_games_act(&mut self, action: RenameAction) {
        use super::CanonicalOrganisationJobKind as Kind;
        match action {
            RenameAction::Preview => self.start_canonical_organisation_job(Kind::Preview),
            RenameAction::Apply => self.start_canonical_organisation_job(Kind::Apply),
            RenameAction::Undo => self.start_canonical_organisation_job(Kind::Rollback),
            RenameAction::ChoosePlatform(name) => {
                let names: BTreeSet<String> = [name].into();
                let scope = super::rename_scope::platform_scope(&self.library, &names);
                self.open_rename_games(scope);
            }
            RenameAction::OpenQuickRename => self.go(Route::QuickRename),
            RenameAction::OpenDatManagement => self.go(Route::Section(Section::Dat)),
            RenameAction::OpenAdvancedRename => {
                self.organisation.view = super::organisation::OrganisationView::VerifiedGames;
                self.go(Route::Section(Section::Build));
            }
            RenameAction::OpenHistory => self.go(Route::Section(Section::History)),
        }
    }

    /// Opens Rename Games for this scope and asks for one preview there.
    pub(super) fn open_rename_games(&mut self, scope: OrganisationScope) {
        if !self.organisation_may_change() {
            self.library_selection.notice = Some(
                "Rename Games is busy. Rename the selection when the current job has finished."
                    .into(),
            );
            return;
        }
        self.canonical_organisation
            .ensure_mode(archivefs_core::dat::rom_organisation::OrganisationMode::RenameInPlace);
        self.canonical_organisation.set_scope(Some(scope));
        self.rename_games.auto_preview = true;
        self.go(Route::RenameGames);
    }

    /// Library right-click on a game: the game, or the whole multi-selection
    /// when it is part of one.
    pub(super) fn rename_from_game(&mut self, game: i64) {
        let library = self.library.clone();
        let ids: Vec<i64> =
            if self.library_selection.contains(game) && self.library_selection.len() > 1 {
                self.library_selection.ids().collect()
            } else {
                vec![game]
            };
        let picked = ids.iter().filter_map(|id| library.game(*id));
        let games = super::rename_scope::scoped_games(picked);
        if games.is_empty() {
            return;
        }
        self.open_rename_games(OrganisationScope::Games {
            games,
            hidden_by_filter: 0,
        });
    }

    /// Library right-click on a platform header.
    pub(super) fn rename_from_platform(&mut self, platform: &str) {
        let names: BTreeSet<String> = [platform.to_string()].into();
        let scope = super::rename_scope::platform_scope(&self.library, &names);
        self.open_rename_games(scope);
    }

    /// The right-click menu of a Library game row/card.
    pub(super) fn rename_game_menu(&mut self, response: &egui::Response, game: i64) {
        let mut chosen = false;
        response.context_menu(|ui| {
            if ui.button("Rename\u{2026}").clicked() {
                chosen = true;
                ui.close();
            }
        });
        if chosen {
            self.rename_from_game(game);
        }
    }

    /// The right-click menu of a Library platform header.
    pub(super) fn rename_platform_menu(&mut self, response: &egui::Response, platform: &str) {
        let mut chosen = false;
        response.context_menu(|ui| {
            if ui
                .button(format!("Rename {platform} games\u{2026}"))
                .clicked()
            {
                chosen = true;
                ui.close();
            }
        });
        if chosen {
            self.rename_from_platform(platform);
        }
    }
}

#[cfg(test)]
#[path = "rename_games_tests.rs"]
mod tests;
