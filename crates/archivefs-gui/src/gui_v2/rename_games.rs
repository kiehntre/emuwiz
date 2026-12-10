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
use crate::ui::page_kit::{self, Chip, ListRow};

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
    /// Open this game's own Rename on Game Details (the case bulk rename
    /// refuses and the one-game rename can decide).
    OpenSingle(std::path::PathBuf),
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

/// Height reserved for one before/after row (a kit `list_row` card).
const ROW_HEIGHT: f32 = 96.0;
const LIST_HEIGHT: f32 = 380.0;

pub(super) fn show_rename_games(
    ui: &mut egui::Ui,
    state: &mut RomOrganisationPageState,
    page: &mut RenameGamesUi,
    input: &PageInput<'_>,
) -> Option<RenameAction> {
    let mut action = None;
    page.shown = ShownSummary::default();
    page_kit::page_header(
        ui,
        "Rename Games",
        "Give your games their verified names. Nothing changes until you apply, and you can undo it.",
        None,
    );

    scope_card(ui, state, page, input, &mut action);

    if let Some(error) = state.error() {
        page_kit::card_frame(ui, |ui| {
            page_kit::status_chip(ui, "Not applied", Chip::Problem);
            ui.label(egui::RichText::new(error).size(page_kit::BODY));
        });
        ui.add_space(page_kit::GAP);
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
        ui.label(
            egui::RichText::new("Checking names. You can leave this page; it keeps going.")
                .size(page_kit::BODY),
        );
    } else if state.scope().is_some() && state.applied().is_none() {
        ui.label(
            egui::RichText::new("Press Check names to see what would change.").size(page_kit::BODY),
        );
    }

    ui.add_space(page_kit::GAP);
    page_kit::advanced_section(ui, "rename-games-advanced", |ui| {
        ui.label(
            egui::RichText::new(
                "DAT management and naming policy live here. The older rename views are unchanged.",
            )
            .size(page_kit::SMALL),
        );
        let choices = [
            ("DAT management", RenameAction::OpenDatManagement),
            (
                "Naming policy and full rename options",
                RenameAction::OpenAdvancedRename,
            ),
            ("Quick Rename (older view)", RenameAction::OpenQuickRename),
            ("Undo history", RenameAction::OpenHistory),
        ];
        ui.horizontal_wrapped(|ui| {
            for (label, next) in choices {
                if page_kit::secondary_button(ui, label).clicked() {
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
    page_kit::card_frame(ui, |ui| {
        match state.scope() {
            Some(scope) => {
                page_kit::status_chip(ui, &format!("Renaming {}", scope.label()), Chip::Neutral)
            }
            None => page_kit::status_chip(ui, "Choose games or a platform", Chip::Attention),
        };
        ui.label(
            egui::RichText::new(
                "Select games in the Library and choose Rename, or pick a platform here.",
            )
            .size(page_kit::BODY),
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
            ui.add_enabled_ui(!input.busy && !page.platform_choice.is_empty(), |ui| {
                if page_kit::secondary_button(ui, "Use this platform").clicked() {
                    *action = Some(RenameAction::ChoosePlatform(page.platform_choice.clone()));
                }
            });
            ui.add_enabled_ui(!input.busy && state.scope().is_some(), |ui| {
                if page_kit::primary_button(ui, "Check names").clicked() {
                    *action = Some(RenameAction::Preview);
                }
            });
        });
        ui.label(
            egui::RichText::new(
                "Names come from each game's saved, verified catalogue match. Guesses are never used.",
            )
            .size(page_kit::SMALL),
        );
    });
    ui.add_space(page_kit::GAP);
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
    page_kit::card_frame(ui, |ui| {
        page_kit::status_chip(
            ui,
            if complete { "Done" } else { "Not finished" },
            if complete {
                Chip::Good
            } else {
                Chip::Attention
            },
        );
        ui.label(egui::RichText::new(message).size(page_kit::BODY));
        if state.rename_undo_offered() {
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if page_kit::primary_button(ui, "Undo").clicked() {
                        *action = Some(RenameAction::Undo);
                    }
                });
                ui.label(
                    egui::RichText::new("Puts every file back to its old name.")
                        .size(page_kit::SMALL),
                );
            });
        } else if let Some(problem) = state.rename_undo_problem() {
            ui.label(egui::RichText::new(problem).size(page_kit::BODY));
        }
    });
    ui.add_space(page_kit::GAP);
}

/// One before/after row. `toggle` is the Selected / Not selected button of a
/// verified row; review rows have none. Returns whether it was clicked.
fn change_row(
    ui: &mut egui::Ui,
    row: &RenameRow,
    toggle: Option<bool>,
    own_action: Option<&'static str>,
) -> bool {
    let subtitle = match &row.reason {
        Some(reason) => reason.clone(),
        None => format!("becomes  {}", row.proposed),
    };
    let labels = [if toggle == Some(true) {
        "Selected"
    } else {
        "Not selected"
    }];
    let own = [own_action.unwrap_or("")];
    let list = ListRow {
        name: &row.current,
        subtitle: &subtitle,
        date: "",
        actions: if toggle.is_some() {
            &labels
        } else if own_action.is_some() {
            &own
        } else {
            &[]
        },
        icon: None,
    };
    let mut clicked = false;
    ui.allocate_ui(egui::vec2(ui.available_width(), ROW_HEIGHT), |ui| {
        clicked = page_kit::list_row(ui, &list).is_some();
    });
    clicked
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
    page_kit::section_title(ui, "Verified names");
    page_kit::status_chip(ui, &format!("Verified: {}", verified.len()), Chip::Good);
    if verified.is_empty() {
        ui.label(egui::RichText::new("No verified renames are ready.").size(page_kit::BODY));
    } else {
        let mut toggled = None;
        egui::ScrollArea::vertical()
            .id_salt("rename-games-verified")
            .max_height(LIST_HEIGHT)
            .show_rows(ui, ROW_HEIGHT + 8.0, verified.len(), |ui, range| {
                for row in &verified[range] {
                    ui.push_id(&row.source, |ui| {
                        let on = state.rename_is_selected(&row.source);
                        if change_row(ui, row, Some(on), None) {
                            toggled = Some((row.source.clone(), !on));
                        }
                    });
                }
            });
        if let Some((source, on)) = toggled {
            state.rename_set_selected(&source, on);
        }
        // Rows drawn are a window of the list; count what exists.
        page.shown.verified = verified.len();
        page.shown.checkboxes = verified.len();
    }
    let count = state.rename_selected_count();
    let incomplete = state.rename_preview_incomplete();
    if verified.is_empty() {
        // Nothing to apply.
    } else {
        let enabled = count > 0 && !busy && !incomplete;
        // Select all must work from zero selected; only Apply waits for a
        // selection. Nothing changes while a job runs.
        let clicked = page_kit::action_bar_with(
            ui,
            &format!("Apply selected changes ({count})"),
            enabled,
            !busy,
            &["Select all", "Select none"],
        );
        match clicked {
            Some(0) => state.rename_request_apply(),
            Some(1) => state.rename_select_all(true),
            Some(2) => state.rename_select_all(false),
            _ => {}
        }
        if incomplete {
            ui.label(
                egui::RichText::new("Some files could not be read, so applying is switched off.")
                    .size(page_kit::BODY),
            );
        }
    }
    apply_confirmation(ui, state, busy, action);
    ui.add_space(page_kit::GAP);

    // Needs review: shown, never applied.
    if !review.is_empty() {
        page_kit::section_title(ui, "Needs review");
        page_kit::status_chip(
            ui,
            &format!("Needs review: {}", review.len()),
            Chip::Attention,
        );
        ui.label(
            egui::RichText::new("These are not renamed. Check them first to get a verified name.")
                .size(page_kit::BODY),
        );
        page.shown.review = review.len();
        read_only_list(ui, "rename-games-review", &review, None);
        ui.add_space(page_kit::GAP);
    }
    if !cannot.is_empty() {
        let title = format!("Can't rename ({})", cannot.len());
        egui::CollapsingHeader::new(egui::RichText::new(&title).size(page_kit::H3).strong())
            .id_salt("rename-games-cannot")
            .default_open(false)
            .show(ui, |ui| {
                page.shown.cannot = cannot.len();
                if let Some(path) = read_only_list(
                    ui,
                    "rename-games-cannot-list",
                    &cannot,
                    Some("Rename on its own"),
                ) {
                    *action = Some(RenameAction::OpenSingle(path));
                }
            });
    }
    if already > 0 {
        ui.label(
            egui::RichText::new(format!(
                "{already} game{} already {} the right name.",
                if already == 1 { "" } else { "s" },
                if already == 1 { "has" } else { "have" }
            ))
            .size(page_kit::BODY),
        );
    }
}

/// Up to this many rows are drawn in full on the page itself (which scrolls),
/// so a short list is never squeezed into a strip of its own at a large UI
/// scale. Longer lists keep their own bounded, virtualised scroll area.
const PLAIN_LIST_ROWS: usize = 8;

fn read_only_list(
    ui: &mut egui::Ui,
    id: &str,
    rows: &[&RenameRow],
    own_action: Option<&'static str>,
) -> Option<std::path::PathBuf> {
    let mut chosen = None;
    if rows.len() <= PLAIN_LIST_ROWS {
        for row in rows {
            ui.push_id((id, &row.source), |ui| {
                if change_row(ui, row, None, own_action) {
                    chosen = Some(std::path::PathBuf::from(&row.source));
                }
            });
        }
        return chosen;
    }
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(LIST_HEIGHT)
        .show_rows(ui, ROW_HEIGHT + 8.0, rows.len(), |ui, range| {
            for row in &rows[range] {
                ui.push_id(&row.source, |ui| {
                    if change_row(ui, row, None, own_action) {
                        chosen = Some(std::path::PathBuf::from(&row.source));
                    }
                });
            }
        });
    chosen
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
    page_kit::card_frame(ui, |ui| {
        ui.label(
            egui::RichText::new(format!(
                "Rename {count} file{}? Only the names change, and Undo stays available.",
                if count == 1 { "" } else { "s" }
            ))
            .size(page_kit::BODY)
            .strong(),
        );
        if let Some(phrase) = state.rename_confirm_phrase(count) {
            ui.label(
                egui::RichText::new(format!("Type '{phrase}' to confirm:")).size(page_kit::BODY),
            );
            ui.text_edit_singleline(state.rename_confirm_text_mut());
        }
        let enabled = !busy && count > 0 && state.rename_may_confirm(count);
        let clicked = ui
            .add_enabled_ui(enabled, |ui| {
                page_kit::action_bar(ui, "Confirm rename", &[])
            })
            .inner;
        if clicked.is_some() {
            state.rename_cancel_apply();
            *action = Some(RenameAction::Apply);
        }
        if page_kit::secondary_button(ui, "Cancel").clicked() {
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
        self.rename_rule_card(ui);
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
            RenameAction::OpenSingle(path) => {
                let library = self.library.clone();
                if let Some(game) = library
                    .games
                    .iter()
                    .find(|g| g.archive.absolute_path == path)
                {
                    self.game_rename.open(game);
                    self.go(Route::Game(game.archive.id));
                }
            }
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
        let ids: Vec<i64> = if self.library_selection.contains(game)
            && self.library_selection.ids().nth(1).is_some()
        {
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
