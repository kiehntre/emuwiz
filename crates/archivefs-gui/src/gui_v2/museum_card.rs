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

/// Draws the card; `picture` draws its cover. Play is offered only when
/// `playable`.
pub(super) fn show(
    ui: &mut egui::Ui,
    card_width: f32,
    title: &str,
    status: &str,
    playable: bool,
    picture: impl FnOnce(&mut egui::Ui),
) -> Option<Click> {
    let mut click = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(card_width);
        ui.vertical(|ui| {
            ui.set_width(card_width);
            picture(ui);
            ui.add(egui::Label::new(egui::RichText::new(title).strong()).wrap());
            let short_status = if status.starts_with("Platform recognised ·") {
                "Platform recognised"
            } else {
                status
            };
            ui.add(egui::Label::new(short_status).wrap())
                .on_hover_text(status);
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
}
