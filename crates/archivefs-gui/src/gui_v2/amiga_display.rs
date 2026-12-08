//! Settings control: Amiga display choices (aspect ratio, scaling, borders,
//! full screen) applied when Amiberry starts an Amiga floppy game. Saved in
//! Blue's settings file; the launch reads them again and writes them only
//! into its private scratch configuration, never into an emulator profile.

use super::App;
use archivefs_core::launch::{AmigaBorders, AmigaDisplaySettings, AmigaScaling};
use eframe::egui;

const PROFILE: &str = "As my Amiberry profile";

fn choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    value: &mut Option<T>,
    options: &[(T, &str)],
) -> bool {
    let current = options
        .iter()
        .find(|(option, _)| Some(*option) == *value)
        .map_or(PROFILE, |(_, text)| *text);
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(label);
        egui::ComboBox::from_id_salt(id)
            .selected_text(current)
            .show_ui(ui, |ui| {
                changed |= ui.selectable_value(value, None, PROFILE).changed();
                for (option, text) in options {
                    changed |= ui.selectable_value(value, Some(*option), *text).changed();
                }
            });
    });
    changed
}

/// Returns whether a choice changed.
pub(super) fn controls(ui: &mut egui::Ui, display: &mut AmigaDisplaySettings) -> bool {
    let mut changed = choice(
        ui,
        "amiga_display_aspect",
        "Aspect-ratio correction",
        &mut display.aspect_correction,
        &[(true, "On"), (false, "Off")],
    );
    changed |= choice(
        ui,
        "amiga_display_scaling",
        "Scaling",
        &mut display.scaling,
        &[
            (AmigaScaling::Automatic, "Automatic"),
            (AmigaScaling::Sharp, "Sharp pixels"),
            (AmigaScaling::Smooth, "Smooth"),
            (AmigaScaling::WholeMultiples, "Whole multiples (sharpest)"),
        ],
    );
    changed |= choice(
        ui,
        "amiga_display_borders",
        "Borders",
        &mut display.borders,
        &[
            (AmigaBorders::Cropped, "Crop automatically"),
            (AmigaBorders::TvStandard, "Standard TV area"),
            (AmigaBorders::FullOverscan, "Full overscan"),
        ],
    );
    changed |= choice(
        ui,
        "amiga_display_fullscreen",
        "Screen",
        &mut display.fullscreen,
        &[(false, "Window"), (true, "Full screen")],
    );
    changed
}

pub(super) fn settings(app: &mut App, ui: &mut egui::Ui) {
    ui.collapsing("Amiga display (Amiberry floppy games)", |ui| {
        ui.label("Used when Blue starts an Amiga floppy game in Amiberry. Your Amiberry profile is never changed; the choice applies only to that private session.");
        if controls(ui, &mut app.amiga_display) {
            app.preferences_dirty = Some(std::time::Instant::now());
        }
    });
}
