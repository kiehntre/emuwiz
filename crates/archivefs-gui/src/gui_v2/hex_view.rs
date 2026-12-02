//! Shared hex rows: offset, sixteen bytes and their text per row, drawn only
//! where visible. Used by the Save Editor and the Hex Workshop.

use crate::ui::theme;
use archivefs_core::save_editor::diff;
use eframe::egui;

/// Rows of `bytes`; rows whose numbers are in the sorted `marked` are
/// highlighted. `scroll_to` brings that row into view once.
pub(super) fn rows(
    ui: &mut egui::Ui,
    bytes: &[u8],
    list_name: &str,
    marked: &[usize],
    scroll_to: Option<usize>,
) {
    let height = ui.text_style_height(&egui::TextStyle::Monospace);
    let mut area = egui::ScrollArea::vertical()
        .id_salt(list_name)
        .max_height(320.0)
        .auto_shrink([false, true]);
    if let Some(row) = scroll_to {
        area = area.vertical_scroll_offset(row as f32 * (height + ui.spacing().item_spacing.y));
    }
    area.show_rows(ui, height, bytes.len().div_ceil(diff::ROW), |ui, rows| {
        for row in rows {
            let text = egui::RichText::new(diff::hex_row(bytes, row)).monospace();
            ui.label(if marked.binary_search(&row).is_ok() {
                text.color(theme::warning(ui))
            } else {
                text
            });
        }
    });
}
