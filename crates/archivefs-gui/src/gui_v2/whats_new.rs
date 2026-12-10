//! What's New: the features added since the build the person last installed,
//! as large cards that each open the feature directly.
//!
//! The list is content only: every card points at an existing route, so a
//! card can never reach anything the sidebar could not. Add a card here when
//! a feature a player can see is merged; drop the oldest when it is no longer
//! new.

use eframe::egui::{self, RichText};

use super::nav_groups::{NavIcon, paint_icon};
use super::routes::{Route, Section, ToolPage};
use crate::ui::page_kit;

/// One new feature: what it is in a plain sentence, and where it opens.
pub(super) struct Card {
    pub title: &'static str,
    pub icon: NavIcon,
    pub line: &'static str,
    pub button: &'static str,
    pub route: Route,
}

/// The cards, newest group first. Plain words: no internal names, no paths.
pub(super) fn cards() -> Vec<Card> {
    vec![
        Card {
            title: "Make your own save editor",
            icon: NavIcon::Disk,
            line: "Give EmuWiz a few copies of a save and it works out where the values are, so you can edit lives, gold or items in a game that has no editor.",
            button: "Open Save Editor",
            route: Route::Tool(ToolPage::SaveEditor),
        },
        Card {
            title: "PS2 cheats that keep your progress",
            icon: NavIcon::Sparkle,
            line: "Find and change values in a PlayStation 2 game and keep the result when you stop playing.",
            button: "Open Mods & Cheats",
            route: Route::Section(Section::Mods),
        },
        Card {
            title: "Flatpak emulators just launch",
            icon: NavIcon::Box,
            line: "Emulators installed as Flatpaks start from Play, and multi-disc games open on the right disc.",
            button: "Choose a game to play",
            route: Route::Section(Section::Launch),
        },
        Card {
            title: "Fix broken links in your library",
            icon: NavIcon::Wrench,
            line: "After an interrupted write, a guided repair shows what is wrong and puts it right, with Undo.",
            button: "Open Problems & Repair",
            route: Route::Section(Section::Problems),
        },
        Card {
            title: "More emulators built in",
            icon: NavIcon::Controller,
            line: "Mesen, Hatari, Atari800, Caprice32 and Amiberry now work from EmuWiz like the others.",
            button: "See your emulators",
            route: Route::Section(Section::Emulators),
        },
        Card {
            title: "Snes9x restore points",
            icon: NavIcon::Undo,
            line: "Go back to an earlier save of a Super Nintendo game. EmuWiz keeps the last ten by default.",
            button: "Open Saves & States",
            route: Route::Section(Section::Saves),
        },
        Card {
            title: "Safer saves in RetroArch",
            icon: NavIcon::Card,
            line: "EmuWiz asks before an older save replaces a newer one, and every restore can be undone.",
            button: "Open Saves & States",
            route: Route::Section(Section::Saves),
        },
        Card {
            title: "Amiga picture styles",
            icon: NavIcon::Palette,
            line: "Choose how an Amiga game looks, such as sharp pixels or a CRT screen.",
            button: "Open Graphics & Enhancements",
            route: Route::Tool(ToolPage::ProfileSettings),
        },
        Card {
            title: "Saturn patches and disc files",
            icon: NavIcon::Puzzle,
            line: "Apply a patch to a Saturn game or swap a disc file, keeping the original and an Undo.",
            button: "Open Mods & Cheats",
            route: Route::Section(Section::Mods),
        },
        Card {
            title: "Play history",
            icon: NavIcon::Clock,
            line: "See what you played and when. It stays on your computer, and you can turn it off or clear it.",
            button: "Open Settings",
            route: Route::Section(Section::Settings),
        },
        Card {
            title: "Artwork and details found for you",
            icon: NavIcon::Picture,
            line: "Covers and game information come from several sources, in the order you prefer.",
            button: "Open Artwork",
            route: Route::Section(Section::Artwork),
        },
        Card {
            title: "Smaller GameCube and Wii games",
            icon: NavIcon::Stack,
            line: "Turn a game into a smaller file that is checked to be identical, with Undo.",
            button: "Open Storage",
            route: Route::Section(Section::Storage),
        },
        Card {
            title: "Game lists update themselves",
            icon: NavIcon::Book,
            line: "The lists EmuWiz uses to recognise your games refresh in the background.",
            button: "Open DAT Management",
            route: Route::Section(Section::Dat),
        },
    ]
}

/// The card on Home that leads to the page. True when its button is pressed.
pub(super) fn home_card(ui: &mut egui::Ui) -> bool {
    let mut open = false;
    page_kit::card_frame(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("New in this build")
                        .size(page_kit::H2)
                        .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "{} new things to try, from your own save editor to built-in emulators.",
                        cards().len()
                    ))
                    .size(page_kit::BODY),
                );
            });
            open = page_kit::primary_button(ui, "See what's new").clicked();
        });
    });
    ui.add_space(page_kit::GAP);
    open
}

/// The page. Returns the route of the card button that was pressed.
pub(super) fn show(ui: &mut egui::Ui) -> Option<Route> {
    grid(ui, "whats-new-cards", &cards())
}

/// Large cards in a grid, each with an icon, one sentence and a button.
/// Returns the route of the button pressed. Shared by pages made of cards.
pub(super) fn grid(ui: &mut egui::Ui, id: &str, cards: &[Card]) -> Option<Route> {
    let mut open = None;
    page_kit::card_grid(ui, id, 380.0, cards.len(), |ui, index| {
        let item = &cards[index];
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
            paint_icon(
                ui.painter(),
                item.icon,
                rect,
                crate::ui::theme::blue::ACCENT,
            );
            ui.label(RichText::new(item.title).size(page_kit::H3).strong());
        });
        ui.label(RichText::new(item.line).size(page_kit::BODY));
        ui.add_space(8.0);
        if page_kit::secondary_button(ui, item.button).clicked() {
            open = Some(item.route.clone());
        }
    });
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_card_is_plain_and_distinct() {
        let cards = cards();
        for item in &cards {
            assert!(!item.title.is_empty() && !item.button.is_empty());
            assert!(item.line.ends_with('.'), "{}: one sentence", item.title);
            assert!(item.line.len() <= 170, "{}: keep it short", item.title);
            for jargon in ["CHD", "SHA", "journal", "schema", "hash", "PR #"] {
                assert!(
                    !item.line.contains(jargon) && !item.title.contains(jargon),
                    "{}: plain words only",
                    item.title
                );
            }
        }
        let mut titles: Vec<_> = cards.iter().map(|c| c.title).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), cards.len(), "no two cards share a title");
    }
}
