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
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

/// The most games listed at once under the search box.
const MAX_TILES: usize = 8;
/// Cover size in a picker tile, and for the picked game.
const TILE_COVER: egui::Vec2 = egui::vec2(120.0, 160.0);
const PICKED_COVER: egui::Vec2 = egui::vec2(120.0, 160.0);

/// The page's own memory: which game is picked and the search typed.
#[derive(Debug, Default)]
pub(super) struct CheatsCentre {
    game: Option<i64>,
    search: String,
    pub(super) known: super::known_discoveries_view::KnownView,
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

impl CheatsCentre {
    /// Opens the page with this game already chosen.
    pub(super) fn pick(&mut self, game: i64) {
        self.game = Some(game);
    }
}

impl App {
    pub(super) fn cheats_centre(&mut self, ui: &mut egui::Ui) {
        kit::page_header(ui, "Cheats Centre", Section::CheatsMods.purpose(), None);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.cheats_game_picker(ui);
                self.cheats_actions(ui);
                self.cheats_saved(ui);
                self.cheats_known(ui);
                ui.add_space(kit::GAP);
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
        kit::section_title(ui, "1 · Choose a game");
        if let Some(game) = &picked {
            kit::card_frame(ui, |ui| {
                ui.horizontal(|ui| {
                    self.picture_tile(ui, game, Kind::Cover, PICKED_COVER);
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new(&game.title)
                                .size(kit::H2)
                                .strong()
                                .color(blue::PRIMARY_TEXT),
                        );
                        ui.label(
                            egui::RichText::new(&game.platform)
                                .size(kit::BODY)
                                .color(blue::SECONDARY_TEXT),
                        );
                        ui.add_space(kit::GAP);
                        if kit::secondary_button(ui, "Choose another game").clicked() {
                            self.cheats_centre.game = None;
                        }
                    });
                });
            });
            return;
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.cheats_centre.search)
                .hint_text("Search your games by name…")
                .font(egui::FontId::proportional(kit::BODY))
                .desired_width(f32::INFINITY),
        );
        ui.add_space(kit::GAP);
        let wanted = self.cheats_centre.search.trim().to_lowercase();
        let tiles: Vec<Game> = library
            .games
            .iter()
            .filter(|game| wanted.is_empty() || game.title.to_lowercase().contains(&wanted))
            .take(MAX_TILES)
            .cloned()
            .collect();
        if tiles.is_empty() {
            ui.label(
                egui::RichText::new("No game matches. Add games from Game Library first.")
                    .size(kit::BODY),
            );
            return;
        }
        let mut chosen = None;
        kit::card_grid(
            ui,
            "cheats_centre_games",
            190.0,
            tiles.len(),
            |ui, index| {
                let game = &tiles[index];
                ui.vertical_centered(|ui| {
                    self.picture_tile(ui, game, Kind::Cover, TILE_COVER);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&game.title)
                                .size(kit::H3)
                                .strong()
                                .color(blue::PRIMARY_TEXT),
                        )
                        .truncate(),
                    );
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&game.platform)
                                .size(kit::SMALL)
                                .color(blue::SECONDARY_TEXT),
                        )
                        .truncate(),
                    );
                    if kit::primary_button(ui, "Choose").clicked() {
                        chosen = Some(game.archive.id);
                    }
                });
            },
        );
        if chosen.is_some() {
            self.cheats_centre.game = chosen;
        }
    }

    /// Step 2: "What do you want to do?", large actions with their warnings.
    fn cheats_actions(&mut self, ui: &mut egui::Ui) {
        kit::section_title(ui, "2 · What do you want to do?");
        let game = self.cheats_centre.game;
        let mut go = None;
        kit::card_grid(
            ui,
            "cheats_centre_actions",
            340.0,
            ACTIONS.len(),
            |ui, index| {
                let action = &ACTIONS[index];
                let enabled = !action.needs_game || game.is_some();
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(action.icon).size(kit::H2));
                    ui.label(
                        egui::RichText::new(action.title)
                            .size(kit::H3)
                            .strong()
                            .color(blue::PRIMARY_TEXT),
                    );
                });
                ui.label(egui::RichText::new(action.say).size(kit::BODY));
                if let Some(warning) = action.warning {
                    ui.label(
                        egui::RichText::new(warning)
                            .size(kit::SMALL)
                            .color(ui.visuals().warn_fg_color),
                    );
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if !enabled {
                        kit::status_chip(ui, "Choose a game first", Chip::Attention);
                    }
                    ui.add_enabled_ui(enabled, |ui| {
                        if kit::primary_button(ui, "Open").clicked() {
                            go = Some((index, (action.route)(game)));
                        }
                    });
                });
            },
        );
        if let Some((index, route)) = go {
            // "Find cheat codes" lands on the Cheats tab, not the Mods tab.
            if index == 0 {
                self.mods.select_cheats();
            }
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
        kit::section_title(ui, "3 · Your cheats for this game");
        self.detail_cheats(ui, &game);
    }

    /// The private list of known, untested discoveries (never applied here).
    fn cheats_known(&mut self, ui: &mut egui::Ui) {
        let game = self
            .cheats_centre
            .game
            .and_then(|id| self.library.game(id).cloned());
        self.cheats_centre.known.show(ui, game.as_ref());
    }

    /// Technical detail and the other cheat tools, collapsed.
    fn cheats_advanced(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        kit::advanced_section(ui, "cheats_centre_advanced", |ui| {
            ui.label(
                egui::RichText::new(
                    "Other cheat tools. Each opens the page that already does it; nothing here \
                     changes your files by itself.",
                )
                .size(kit::BODY),
            );
            ui.horizontal_wrapped(|ui| {
                if kit::secondary_button(ui, "Cheat extras").clicked() {
                    go = Some(Route::Tool(ToolPage::CheatExtras));
                }
                if kit::secondary_button(ui, "Mods & patches").clicked() {
                    go = Some(Route::Section(Section::Mods));
                }
                if kit::secondary_button(ui, "Memory cards").clicked() {
                    go = Some(Route::Tool(ToolPage::MemoryCards));
                }
            });
        });
        if let Some(route) = go {
            self.go(route);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_opens_the_existing_page_for_the_picked_game() {
        let routes: Vec<Route> = ACTIONS.iter().map(|a| (a.route)(Some(7))).collect();
        assert_eq!(
            routes[0],
            Route::Task {
                section: Section::Mods,
                game: 7
            }
        );
        assert_eq!(routes[1], Route::CheatFinder(7));
        assert_eq!(
            routes[2],
            Route::Task {
                section: Section::Launch,
                game: 7
            }
        );
        assert_eq!(routes[3], Route::Game(7));
        // Save pages are the single existing implementations.
        assert_eq!(routes[4], Route::Tool(ToolPage::SaveManager));
        assert_eq!(routes[5], Route::Tool(ToolPage::SaveEditor));
    }

    #[test]
    fn only_game_actions_need_a_game_and_none_opens_without_one_by_accident() {
        let needs: Vec<bool> = ACTIONS.iter().map(|a| a.needs_game).collect();
        assert_eq!(needs, [true, true, true, true, false, false]);
        for action in ACTIONS.iter().filter(|a| a.needs_game) {
            // Without a game the button is disabled; the fallback is a page, never a launch.
            assert!(!matches!(
                (action.route)(None),
                Route::Task {
                    section: Section::Launch,
                    ..
                }
            ));
        }
    }

    #[test]
    fn the_warnings_stay_at_their_actions() {
        assert!(
            ACTIONS[1]
                .warning
                .is_some_and(|w| w.contains("Keep Progress"))
        );
        assert!(ACTIONS[4].warning.is_some_and(|w| w.contains("Undo")));
        assert!(
            ACTIONS[5]
                .warning
                .is_some_and(|w| w.contains("proposed values"))
        );
    }
}
