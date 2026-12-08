//! Cheats Centre: one destination for cheats, built only from existing
//! pages and backends. It owns navigation and presentation: pick a game, say
//! what you want to do, and every action opens the existing page for it.
//! The saved-cheats list is Game Details' own card (`detail_cheats`), shown
//! here for the picked game, so there is no second copy of that page.
//!
//! Technical detail (where the cheat library is kept, the other cheat
//! tools) sits in a collapsed Advanced section.

use eframe::egui;

use super::{
    App,
    library::Game,
    media_sources::Kind,
    routes::{Route, Section, ToolPage},
};
use crate::ui::components::{self as widgets, ActionStyle, StatusTone};
use crate::ui::theme;

/// The most games listed at once under the search box.
const MAX_ROWS: usize = 8;
/// Cover size in a picker row, and for the picked game.
const ROW_COVER: egui::Vec2 = egui::vec2(48.0, 64.0);
const PICKED_COVER: egui::Vec2 = egui::vec2(96.0, 128.0);

/// The page's own memory: which game is picked and the search typed.
#[derive(Debug, Default)]
pub(super) struct CheatsCentre {
    game: Option<i64>,
    search: String,
}

/// One thing the person can do, with the page it opens.
struct Action {
    icon: &'static str,
    title: &'static str,
    say: &'static str,
    /// The warning that belongs at this action, shown beside it.
    warning: Option<&'static str>,
    needs_game: bool,
    route: fn(Option<i64>) -> Route,
}

fn game_route(game: Option<i64>, section: Section) -> Route {
    game.map_or(Route::Section(section), |game| Route::Task {
        section,
        game,
    })
}

const ACTIONS: [Action; 6] = [
    Action {
        icon: "🔎",
        title: "Find cheat codes",
        say: "Search the cheat catalogues for this game.",
        warning: None,
        needs_game: true,
        route: |game| game_route(game, Section::Mods),
    },
    Action {
        icon: "🎯",
        title: "Find a value myself",
        say: "Play the game and search its memory for lives, health or money.",
        warning: Some(
            "Runs the game in its own window. Your real saves are not touched unless you turn on Keep Progress there.",
        ),
        needs_game: true,
        route: |game| game.map_or(Route::Section(Section::Mods), Route::CheatFinder),
    },
    Action {
        icon: "▶",
        title: "Play with cheats",
        say: "Start the game with the cheats you ticked.",
        warning: None,
        needs_game: true,
        route: |game| game_route(game, Section::Launch),
    },
    Action {
        icon: "📒",
        title: "My saved cheats",
        say: "Tick, edit or delete the cheats you keep for this game.",
        warning: None,
        needs_game: true,
        route: |game| game.map_or(Route::Section(Section::Games), Route::Game),
    },
    Action {
        icon: "💾",
        title: "Keep progress",
        say: "Save and recover what a cheat session did in the game.",
        warning: Some(
            "Your own memory card is only changed after a backup, and Undo stays available.",
        ),
        needs_game: false,
        route: |_| Route::Tool(ToolPage::SaveManager),
    },
    Action {
        icon: "✏",
        title: "Edit a save",
        say: "Change money, lives or items in a save file.",
        warning: Some("You see the original and proposed values before anything is written."),
        needs_game: false,
        route: |_| Route::Tool(ToolPage::SaveEditor),
    },
];

impl App {
    pub(super) fn cheats_centre(&mut self, ui: &mut egui::Ui) {
        widgets::page_header_with_icon(
            ui,
            "✨",
            "Cheats Centre",
            "Find, apply and keep cheats for your games.",
        );
        ui.add_space(theme::SPACE_MD);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.cheats_game_picker(ui);
                ui.add_space(theme::SPACE_LG);
                self.cheats_actions(ui);
                self.cheats_saved(ui);
                ui.add_space(theme::SPACE_LG);
                self.cheats_advanced(ui);
            });
    }

    /// Step 1: the picked game with its cover, or a search with covers.
    fn cheats_game_picker(&mut self, ui: &mut egui::Ui) {
        let library = self.library.clone();
        let picked = self
            .cheats_centre
            .game
            .and_then(|id| library.game(id).cloned());
        ui.strong("1 · Choose a game");
        ui.add_space(theme::SPACE_XS);
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(game) = &picked {
                ui.horizontal(|ui| {
                    self.picture_tile(ui, game, Kind::Cover, PICKED_COVER);
                    ui.vertical(|ui| {
                        ui.heading(&game.title);
                        ui.label(egui::RichText::new(&game.platform).color(theme::muted(ui)));
                        ui.add_space(theme::SPACE_SM);
                        if widgets::action_button(
                            ui,
                            "Choose another game",
                            ActionStyle::Quiet,
                            true,
                        )
                        .clicked()
                        {
                            self.cheats_centre.game = None;
                        }
                    });
                });
                return;
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.cheats_centre.search)
                    .hint_text("Search your games by name…")
                    .desired_width(f32::INFINITY),
            );
            let wanted = self.cheats_centre.search.trim().to_lowercase();
            let rows: Vec<&Game> = library
                .games
                .iter()
                .filter(|game| wanted.is_empty() || game.title.to_lowercase().contains(&wanted))
                .take(MAX_ROWS)
                .collect();
            if rows.is_empty() {
                ui.label("No game matches. Add games from Library first.");
            }
            for game in rows {
                if self.cheats_game_row(ui, game) {
                    self.cheats_centre.game = Some(game.archive.id);
                }
            }
        });
    }

    /// One readable row: cover, title, system. True when it was clicked.
    fn cheats_game_row(&mut self, ui: &mut egui::Ui, game: &Game) -> bool {
        let mut clicked = false;
        ui.horizontal(|ui| {
            self.picture_tile(ui, game, Kind::Cover, ROW_COVER);
            ui.vertical(|ui| {
                ui.label(egui::RichText::new(&game.title).strong());
                ui.label(egui::RichText::new(&game.platform).color(theme::muted(ui)));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                clicked =
                    widgets::action_button(ui, "Choose", ActionStyle::Primary, true).clicked();
            });
        });
        clicked
    }

    /// Step 2: "What do you want to do?", large actions with their warnings.
    fn cheats_actions(&mut self, ui: &mut egui::Ui) {
        ui.strong("2 · What do you want to do?");
        ui.add_space(theme::SPACE_XS);
        let game = self.cheats_centre.game;
        let mut go = None;
        for action in &ACTIONS {
            let enabled = !action.needs_game || game.is_some();
            widgets::card(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(action.icon).size(28.0));
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(action.title).size(18.0).strong());
                        ui.label(action.say);
                        if let Some(warning) = action.warning {
                            ui.label(
                                egui::RichText::new(warning).color(ui.visuals().warn_fg_color),
                            );
                        }
                        if !enabled {
                            widgets::status_badge(ui, "Choose a game first", StatusTone::Pending);
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::action_button(ui, "Open", ActionStyle::Primary, enabled)
                            .clicked()
                        {
                            go = Some((action.route)(game));
                        }
                    });
                });
            });
            ui.add_space(theme::SPACE_SM);
        }
        if let Some(route) = go {
            self.go(route);
        }
    }

    /// The picked game's saved cheats: Game Details' own card, unchanged.
    fn cheats_saved(&mut self, ui: &mut egui::Ui) {
        let Some(game) = self
            .cheats_centre
            .game
            .and_then(|id| self.library.game(id).cloned())
        else {
            return;
        };
        ui.add_space(theme::SPACE_MD);
        ui.strong("3 · Your cheats for this game");
        ui.add_space(theme::SPACE_XS);
        self.detail_cheats(ui, &game);
    }

    /// Technical detail and the other cheat tools, collapsed.
    fn cheats_advanced(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        widgets::collapsible_section(ui, "cheats_centre_advanced", "Advanced", false, |ui| {
            ui.label(
                "Other cheat tools. Each opens the page that already does it; nothing here changes \
                 your files by itself.",
            );
            ui.horizontal_wrapped(|ui| {
                if widgets::action_button(ui, "Cheat extras", ActionStyle::Secondary, true)
                    .clicked()
                {
                    go = Some(Route::Tool(ToolPage::CheatExtras));
                }
                if widgets::action_button(ui, "Mods & patches", ActionStyle::Secondary, true)
                    .clicked()
                {
                    go = Some(Route::Section(Section::Mods));
                }
                if widgets::action_button(ui, "Memory cards", ActionStyle::Secondary, true)
                    .clicked()
                {
                    go = Some(Route::Tool(ToolPage::MemoryCards));
                }
            });
        });
        if let Some(route) = go {
            self.go(route);
        }
    }
}
