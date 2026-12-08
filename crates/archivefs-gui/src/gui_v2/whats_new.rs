//! What's New: the features added since the build the person last installed,
//! as large cards that each open the feature directly.
//!
//! The list is content only: every card points at an existing route, so a
//! card can never reach anything the sidebar could not. Add a card here when
//! a feature a player can see is merged; drop the oldest when it is no longer
//! new.

use eframe::egui::{self, RichText};

use super::routes::{Route, Section, ToolPage};
use super::simple_shell::palette;
use crate::ui::theme::blue;

/// One new feature: what it is in a plain sentence, and where it opens.
pub(super) struct Card {
    pub title: &'static str,
    pub line: &'static str,
    pub button: &'static str,
    pub route: Route,
}

/// The cards, newest group first. Plain words: no internal names, no paths.
pub(super) fn cards() -> Vec<Card> {
    vec![
        Card {
            title: "Make your own save editor",
            line: "Give EmuWiz a few copies of a save and it works out where the values are, so you can edit lives, gold or items in a game that has no editor.",
            button: "Open Save Editor",
            route: Route::Tool(ToolPage::SaveEditor),
        },
        Card {
            title: "PS2 cheats that keep your progress",
            line: "Find and change values in a PlayStation 2 game and keep the result when you stop playing.",
            button: "Open Mods & Cheats",
            route: Route::Section(Section::Mods),
        },
        Card {
            title: "Flatpak emulators just launch",
            line: "Emulators installed as Flatpaks start from Play, and multi-disc games open on the right disc.",
            button: "Choose a game to play",
            route: Route::Section(Section::Launch),
        },
        Card {
            title: "Fix broken links in your library",
            line: "After an interrupted write, a guided repair shows what is wrong and puts it right, with Undo.",
            button: "Open Problems & Repair",
            route: Route::Section(Section::Problems),
        },
        Card {
            title: "More emulators built in",
            line: "Mesen, Hatari, Atari800, Caprice32 and Amiberry now work from EmuWiz like the others.",
            button: "See your emulators",
            route: Route::Section(Section::Emulators),
        },
        Card {
            title: "Snes9x restore points",
            line: "Go back to an earlier save of a Super Nintendo game. EmuWiz keeps the last ten by default.",
            button: "Open Saves & States",
            route: Route::Section(Section::Saves),
        },
        Card {
            title: "Safer saves in RetroArch",
            line: "EmuWiz asks before an older save replaces a newer one, and every restore can be undone.",
            button: "Open Saves & States",
            route: Route::Section(Section::Saves),
        },
        Card {
            title: "Amiga picture styles",
            line: "Choose how an Amiga game looks, such as sharp pixels or a CRT screen.",
            button: "Open Mods & Cheats",
            route: Route::Section(Section::Mods),
        },
        Card {
            title: "Saturn patches and disc files",
            line: "Apply a patch to a Saturn game or swap a disc file, keeping the original and an Undo.",
            button: "Open Mods & Cheats",
            route: Route::Section(Section::Mods),
        },
        Card {
            title: "Play history",
            line: "See what you played and when. It stays on your computer, and you can turn it off or clear it.",
            button: "Open Settings",
            route: Route::Section(Section::Settings),
        },
        Card {
            title: "Artwork and details found for you",
            line: "Covers and game information come from several sources, in the order you prefer.",
            button: "Open Artwork",
            route: Route::Section(Section::Artwork),
        },
        Card {
            title: "Smaller GameCube and Wii games",
            line: "Turn a game into a smaller file that is checked to be identical, with Undo.",
            button: "Open Storage",
            route: Route::Section(Section::Storage),
        },
        Card {
            title: "Game lists update themselves",
            line: "The lists EmuWiz uses to recognise your games refresh in the background.",
            button: "Open DAT Management",
            route: Route::Section(Section::Dat),
        },
    ]
}

/// The columns that fit `available` points, at least one and at most three.
pub(super) fn columns(available: f32) -> usize {
    const MIN_CARD: f32 = 380.0;
    ((available / MIN_CARD) as usize).clamp(1, 3)
}

/// The card on Home that leads to the page. True when its button is pressed.
pub(super) fn home_card(ui: &mut egui::Ui) -> bool {
    let mut open = false;
    egui::Frame::new()
        .fill(blue::CARD_SURFACE_TOP)
        .stroke(egui::Stroke::new(1.5_f32, palette::ACCENT))
        .corner_radius(14)
        .inner_margin(egui::Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("New in this build").size(22.0).strong());
                    ui.label(
                        RichText::new(format!(
                            "{} new things to try, from your own save editor to built-in emulators.",
                            cards().len()
                        ))
                        .size(16.0),
                    );
                });
                let button = egui::Button::new(RichText::new("See what's new").size(18.0))
                    .min_size(egui::vec2(200.0, 42.0));
                open = ui.add(button).clicked();
            });
        });
    ui.add_space(14.0);
    open
}

/// The page. Returns the route of the card button that was pressed.
pub(super) fn show(ui: &mut egui::Ui) -> Option<Route> {
    let mut open = None;
    ui.label(
        RichText::new("What's new")
            .size(30.0)
            .strong()
            .color(palette::ACCENT),
    );
    ui.label(RichText::new("Everything added since the last build you installed. Press a button to go straight to it.").size(17.0));
    ui.add_space(14.0);
    let cards = cards();
    let spacing = 14.0;
    let count = columns(ui.available_width());
    let width = (ui.available_width() - spacing * (count as f32 - 1.0)) / count as f32;
    for row in cards.chunks(count) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = spacing;
            for card in row {
                ui.allocate_ui(egui::vec2(width, 0.0), |ui| {
                    egui::Frame::new()
                        .fill(blue::CARD_SURFACE_TOP)
                        .stroke(egui::Stroke::new(1.0_f32, palette::BORDER_SUBTLE))
                        .corner_radius(14)
                        .inner_margin(egui::Margin::same(18))
                        .show(ui, |ui| {
                            ui.set_width(width - 38.0);
                            ui.set_min_height(150.0);
                            ui.label(RichText::new(card.title).size(21.0).strong());
                            ui.add_space(4.0);
                            ui.label(RichText::new(card.line).size(16.0));
                            ui.add_space(10.0);
                            let button = egui::Button::new(RichText::new(card.button).size(17.0))
                                .min_size(egui::vec2(220.0, 38.0));
                            if ui.add(button).clicked() {
                                open = Some(card.route.clone());
                            }
                        });
                });
            }
        });
        ui.add_space(spacing);
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_card_is_plain_and_distinct() {
        let cards = cards();
        for card in &cards {
            assert!(!card.title.is_empty() && !card.button.is_empty());
            assert!(card.line.ends_with('.'), "{}: one sentence", card.title);
            assert!(card.line.len() <= 170, "{}: keep it short", card.title);
            for jargon in ["CHD", "SHA", "journal", "schema", "hash", "PR #"] {
                assert!(
                    !card.line.contains(jargon) && !card.title.contains(jargon),
                    "{}: plain words only",
                    card.title
                );
            }
        }
        let mut titles: Vec<_> = cards.iter().map(|c| c.title).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), cards.len(), "no two cards share a title");
    }

    #[test]
    fn columns_follow_the_width_and_never_clip() {
        assert_eq!(columns(300.0), 1);
        assert_eq!(columns(800.0), 2);
        assert_eq!(columns(1700.0), 3);
        assert_eq!(columns(5000.0), 3);
    }
}
