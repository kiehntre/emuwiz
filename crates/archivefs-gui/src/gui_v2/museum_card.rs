//! One title card in the Museum's platform grid.
//!
//! The grid lays its cards out in a row (`ui.horizontal`), and a card drawn
//! straight into that row inherited its horizontal layout: the cover, title,
//! status and buttons were placed side by side in the fixed card width, so
//! the title ran under the buttons (#753 acceptance). The card body is now
//! its own top-down column.

use eframe::egui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Click {
    Details,
    Play,
}

/// The cover's height when the window has room for it.
pub(super) const COVER_HEIGHT: f32 = 180.0;
/// A shorter cover than this is no picture at all; the grid scrolls instead.
const MIN_COVER_HEIGHT: f32 = 64.0;

/// The card's height around its cover, for a title on one line: the frame,
/// the title, the status, the buttons and the spacing between them.
pub(super) fn height_around_cover(ui: &egui::Ui) -> f32 {
    let spacing = ui.spacing();
    let line = ui.text_style_height(&egui::TextStyle::Body);
    let button = spacing
        .interact_size
        .y
        .max(line + 2.0 * spacing.button_padding.y);
    egui::Frame::group(ui.style()).total_margin().sum().y
        + 3.0 * spacing.item_spacing.y
        + 2.0 * line
        + button
}

/// The cover height that keeps a whole card, buttons included, inside
/// `available` height. On a 1280x720 window the page above the grid leaves
/// less than a full-height card, and Details and Play were below the visible
/// area (#753): the cover gives way first, never the buttons.
pub(super) fn cover_height(ui: &egui::Ui, available: f32) -> f32 {
    (available - height_around_cover(ui))
        .floor()
        .clamp(MIN_COVER_HEIGHT, COVER_HEIGHT)
}

/// Draws the card; `picture` draws its cover. Play is offered only when
/// `playable`. `one_line` keeps the title and the status to one line each
/// (the whole text on hover): the grid asks for it when it had to shorten the
/// cover, so the card's height is the one the cover was sized for.
pub(super) fn show(
    ui: &mut egui::Ui,
    card_width: f32,
    title: &str,
    status: &str,
    playable: bool,
    one_line: bool,
    picture: impl FnOnce(&mut egui::Ui),
) -> Option<Click> {
    let mut click = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(card_width);
        ui.vertical(|ui| {
            ui.set_width(card_width);
            picture(ui);
            let short_status = if status.starts_with("Platform recognised ·") {
                "Platform recognised"
            } else {
                status
            };
            let title_label = egui::Label::new(egui::RichText::new(title).strong());
            let status_label = egui::Label::new(short_status);
            if one_line {
                ui.add(title_label.truncate()).on_hover_text(title);
                ui.add(status_label.truncate()).on_hover_text(status);
            } else {
                ui.add(title_label.wrap());
                ui.add(status_label.wrap()).on_hover_text(status);
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Details").clicked() {
                    click = Some(Click::Details);
                }
                if playable && ui.button("Play").clicked() {
                    click = Some(Click::Play);
                }
            });
        });
    });
    click
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text galley's rectangle, by its text.
    fn text_rects(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(text) => out.push((
                    text.galley.text().to_owned(),
                    text.galley.rect.translate(text.pos.to_vec2()),
                )),
                egui::Shape::Vec(nested) => nested.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    }

    #[test]
    fn the_title_and_status_never_overlap_the_buttons_in_a_grid_row() {
        let context = egui::Context::default();
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 1000.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    // The grid draws its cards inside a horizontal row.
                    ui.horizontal(|ui| {
                        show(
                            ui,
                            480.0,
                            "Solid Gold (a long title that needs its own line)",
                            "Platform recognised · from the folder name",
                            true,
                            false,
                            |ui| {
                                ui.allocate_space(egui::vec2(480.0, 180.0));
                            },
                        );
                    });
                });
            },
        );
        let rects = text_rects(&output);
        let find = |needle: &str| {
            rects
                .iter()
                .find(|(text, _)| text.contains(needle))
                .map(|(_, rect)| *rect)
                .unwrap_or_else(|| panic!("{needle} not drawn: {rects:?}"))
        };
        let title = find("Solid Gold");
        let status = find("Platform recognised");
        let details = find("Details");
        let play = find("Play");
        for (name, text) in [("title", title), ("status", status)] {
            assert!(!text.intersects(details), "{name} overlaps Details");
            assert!(!text.intersects(play), "{name} overlaps Play");
        }
        // Stacked under the cover, in reading order.
        assert!(title.min.y >= 180.0, "{title:?}");
        assert!(status.min.y >= title.max.y, "{status:?} {title:?}");
        assert!(details.min.y >= status.max.y, "{details:?} {status:?}");
    }

    /// What the grid does: the cover is sized from the height that is left.
    fn card_in_window(height: f32) -> (f32, f32, Vec<(String, egui::Rect)>) {
        let context = egui::Context::default();
        let mut cover = 0.0;
        let mut bottom = 0.0;
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, height),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    bottom = ui.max_rect().bottom();
                    cover = cover_height(ui, ui.available_height());
                    ui.horizontal(|ui| {
                        show(
                            ui,
                            240.0,
                            "Ninja JaJaMaru - The Legend of the Golden Castle (USA, Europe)",
                            "Identified · not yet checked for play in this window",
                            true,
                            cover < COVER_HEIGHT,
                            |ui| {
                                ui.allocate_space(egui::vec2(240.0, cover));
                            },
                        );
                    });
                });
            },
        );
        (cover, bottom, text_rects(&output))
    }

    #[test]
    fn a_short_window_shrinks_the_cover_and_keeps_the_buttons_in_view() {
        let (cover, bottom, rects) = card_in_window(200.0);
        assert!((MIN_COVER_HEIGHT..COVER_HEIGHT).contains(&cover), "{cover}");
        for wanted in ["Details", "Play"] {
            let rect = rects
                .iter()
                .find(|(text, _)| text == wanted)
                .map(|(_, rect)| *rect)
                .unwrap_or_else(|| panic!("{wanted} not drawn: {rects:?}"));
            assert!(rect.max.y <= bottom, "{wanted} {rect:?} below {bottom}");
        }
    }

    #[test]
    fn a_tall_window_keeps_the_full_cover() {
        let (cover, _, _) = card_in_window(1000.0);
        assert_eq!(cover, COVER_HEIGHT);
    }
}
