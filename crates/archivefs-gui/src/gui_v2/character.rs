//! Mr Wizzy's character art, in one place.
//!
//! Every screen asks `face(ui, mood, size, accent)`; nothing else decides what he
//! looks like. The art is replaceable without touching any page:
//!
//! 1. A picture the person (or a developer) drops into
//!    `<EmuWiz config folder>/mr-wizzy/art/` is used at once on the next start:
//!    `neutral.png`, `helpful.png`, `thinking.png`, `warning.png`, `concerned.png`,
//!    `success.png`, and `default.png` for any mood without its own file.
//! 2. Finished art that ships with EmuWiz is listed in `bundled` (one
//!    `include_bytes!` line per picture).
//! 3. Until then a small painted placeholder is drawn.
//!
//! Pictures are square-ish PNG/JPEG/WebP; they are scaled to the slot and never
//! stretched out of shape.

use super::guidance::MascotState;
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The folder inside the EmuWiz config folder that holds replacement art.
const ART_FOLDER: [&str; 2] = ["mr-wizzy", "art"];

/// The file stem for a mood, and the stem used when a mood has no file.
pub(super) fn art_stem(mood: MascotState) -> &'static str {
    match mood {
        MascotState::Neutral => "neutral",
        MascotState::Helpful => "helpful",
        MascotState::Thinking => "thinking",
        MascotState::Warning => "warning",
        MascotState::Concerned => "concerned",
        MascotState::Success => "success",
    }
}
const DEFAULT_STEM: &str = "default";
/// Extensions looked for, in order.
const EXTENSIONS: [&str; 3] = ["png", "webp", "jpg"];

/// Finished art that ships inside EmuWiz, by file stem. Add one line per
/// picture, for example `("helpful", include_bytes!("../../assets/mr_wizzy/helpful.png"))`.
fn bundled(_stem: &str) -> Option<&'static [u8]> {
    None
}

/// The art folder under a config folder.
pub(super) fn art_dir_in(config: &Path) -> PathBuf {
    ART_FOLDER
        .iter()
        .fold(config.to_path_buf(), |dir, part| dir.join(part))
}

/// A picture for `mood` from `dir`: its own file, else `default`.
pub(super) fn load_art_from(dir: &Path, mood: MascotState) -> Option<egui::ColorImage> {
    for stem in [art_stem(mood), DEFAULT_STEM] {
        for extension in EXTENSIONS {
            let path = dir.join(format!("{stem}.{extension}"));
            // A missing file is the normal case; a damaged one falls through
            // to the next choice instead of breaking the page.
            if let Ok(bytes) = std::fs::read(&path)
                && let Some(image) = decode(&bytes)
            {
                return Some(image);
            }
        }
    }
    None
}

fn decode(bytes: &[u8]) -> Option<egui::ColorImage> {
    let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

/// What has been decided for each mood this run: loaded once, never per frame.
#[derive(Clone, Default)]
struct Loaded(HashMap<&'static str, Option<egui::TextureHandle>>);

/// Mr Wizzy's face for this mood at `size` points square.
pub(super) fn face(ui: &mut egui::Ui, mood: MascotState, size: f32, accent: egui::Color32) {
    let id = egui::Id::new("mr_wizzy_character_art");
    let stem = art_stem(mood);
    let mut loaded: Loaded = ui
        .ctx()
        .data_mut(|data| data.get_temp(id).unwrap_or_default());
    if !loaded.0.contains_key(stem) {
        let image = bundled(stem)
            .or_else(|| bundled(DEFAULT_STEM))
            .and_then(decode)
            .or_else(|| {
                archivefs_core::app_dirs::config_dir()
                    .ok()
                    .and_then(|config| load_art_from(&art_dir_in(&config), mood))
            });
        let texture = image.map(|image| {
            ui.ctx().load_texture(
                format!("mr-wizzy-{stem}"),
                image,
                egui::TextureOptions::LINEAR,
            )
        });
        loaded.0.insert(stem, texture);
        ui.ctx()
            .data_mut(|data| data.insert_temp(id, loaded.clone()));
    }
    match loaded.0.get(stem).and_then(Option::as_ref) {
        Some(texture) => {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
            let fit = texture.size_vec2();
            let scale = (size / fit.x).min(size / fit.y);
            let shown = egui::Rect::from_center_size(rect.center(), fit * scale);
            ui.painter().image(
                texture.id(),
                shown,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        None => paint_placeholder(ui, mood, size, accent),
    }
}

/// A small painted placeholder for the character while the final artwork is
/// chosen: hat, face, beard and an expression that follows the message's mood.
/// Painted, not bitmap, so it stays sharp at every scale.
fn paint_placeholder(ui: &mut egui::Ui, mood: MascotState, size: f32, accent: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let c = rect.center();
    let u = size / 56.0;
    painter.circle_filled(c, size * 0.5, egui::Color32::from_rgb(20, 28, 70));
    painter.circle_stroke(c, size * 0.5 - 0.5, egui::Stroke::new(1.5 * u, accent));
    // Beard, then face, then hat over the forehead.
    painter.add(egui::Shape::convex_polygon(
        vec![
            c + egui::vec2(-15.0 * u, 2.0 * u),
            c + egui::vec2(15.0 * u, 2.0 * u),
            c + egui::vec2(0.0, 24.0 * u),
        ],
        egui::Color32::from_rgb(240, 243, 255),
        egui::Stroke::NONE,
    ));
    painter.circle_filled(
        c + egui::vec2(0.0, -3.0 * u),
        12.0 * u,
        egui::Color32::from_rgb(243, 203, 166),
    );
    painter.add(egui::Shape::convex_polygon(
        vec![
            c + egui::vec2(-17.0 * u, -8.0 * u),
            c + egui::vec2(17.0 * u, -8.0 * u),
            c + egui::vec2(8.0 * u, -26.0 * u),
        ],
        egui::Color32::from_rgb(90, 63, 224),
        egui::Stroke::NONE,
    ));
    painter.line_segment(
        [
            c + egui::vec2(-17.0 * u, -8.0 * u),
            c + egui::vec2(17.0 * u, -8.0 * u),
        ],
        egui::Stroke::new(2.5 * u, egui::Color32::from_rgb(255, 216, 74)),
    );
    let ink = egui::Color32::from_rgb(42, 47, 110);
    let brow = egui::Stroke::new(1.6 * u, egui::Color32::WHITE);
    let (left, right) = (
        c + egui::vec2(-5.0 * u, -3.0 * u),
        c + egui::vec2(5.0 * u, -3.0 * u),
    );
    match mood {
        MascotState::Success => {
            // Happy closed eyes and a smile.
            for eye in [left, right] {
                painter.line_segment(
                    [
                        eye + egui::vec2(-2.5 * u, 0.5 * u),
                        eye + egui::vec2(0.0, -1.5 * u),
                    ],
                    egui::Stroke::new(1.6 * u, ink),
                );
                painter.line_segment(
                    [
                        eye + egui::vec2(0.0, -1.5 * u),
                        eye + egui::vec2(2.5 * u, 0.5 * u),
                    ],
                    egui::Stroke::new(1.6 * u, ink),
                );
            }
        }
        _ => {
            painter.circle_filled(left, 1.9 * u, ink);
            painter.circle_filled(right, 1.9 * u, ink);
        }
    }
    // Brows and mouth carry the mood.
    let (lb, rb): ((f32, f32), (f32, f32)) = match mood {
        MascotState::Thinking => ((0.0, 0.0), (-2.5, -2.5)),
        MascotState::Warning => ((1.5, -1.5), (-1.5, 1.5)),
        MascotState::Concerned => ((-1.5, 1.5), (1.5, -1.5)),
        _ => ((0.0, 0.0), (0.0, 0.0)),
    };
    painter.line_segment(
        [
            left + egui::vec2(-3.0 * u, (-4.0 + lb.0) * u),
            left + egui::vec2(3.0 * u, (-4.0 + lb.1) * u),
        ],
        brow,
    );
    painter.line_segment(
        [
            right + egui::vec2(-3.0 * u, (-4.0 + rb.0) * u),
            right + egui::vec2(3.0 * u, (-4.0 + rb.1) * u),
        ],
        brow,
    );
    let mouth = c + egui::vec2(0.0, 5.0 * u);
    match mood {
        MascotState::Success | MascotState::Helpful | MascotState::Neutral => {
            painter.line_segment(
                [
                    mouth + egui::vec2(-3.0 * u, 0.0),
                    mouth + egui::vec2(0.0, 1.5 * u),
                ],
                egui::Stroke::new(1.4 * u, ink),
            );
            painter.line_segment(
                [
                    mouth + egui::vec2(0.0, 1.5 * u),
                    mouth + egui::vec2(3.0 * u, 0.0),
                ],
                egui::Stroke::new(1.4 * u, ink),
            );
        }
        _ => {
            painter.line_segment(
                [
                    mouth + egui::vec2(-2.5 * u, 1.0 * u),
                    mouth + egui::vec2(2.5 * u, 1.0 * u),
                ],
                egui::Stroke::new(1.4 * u, ink),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(path: &Path, colour: [u8; 4], side: u32) {
        let image = image::RgbaImage::from_pixel(side, side, image::Rgba(colour));
        image.save(path).expect("write the test picture");
    }

    #[test]
    fn a_mood_uses_its_own_file_then_default_then_the_placeholder() {
        let dir = tempfile::tempdir().expect("scratch folder");
        // Nothing there: the painted placeholder is used.
        assert!(load_art_from(dir.path(), MascotState::Helpful).is_none());

        write_png(&dir.path().join("default.png"), [1, 2, 3, 255], 4);
        let fallback = load_art_from(dir.path(), MascotState::Helpful).expect("default");
        assert_eq!(fallback.size, [4, 4]);

        write_png(&dir.path().join("helpful.png"), [9, 9, 9, 255], 8);
        let own = load_art_from(dir.path(), MascotState::Helpful).expect("its own file");
        assert_eq!(own.size, [8, 8], "a mood's own file wins over default");
        // Another mood still gets the default.
        let other = load_art_from(dir.path(), MascotState::Warning).expect("default");
        assert_eq!(other.size, [4, 4]);
    }

    #[test]
    fn a_damaged_picture_falls_through_instead_of_breaking_the_page() {
        let dir = tempfile::tempdir().expect("scratch folder");
        std::fs::write(dir.path().join("success.png"), b"not a picture").unwrap();
        assert!(load_art_from(dir.path(), MascotState::Success).is_none());
        write_png(&dir.path().join("default.png"), [5, 5, 5, 255], 6);
        let image = load_art_from(dir.path(), MascotState::Success).expect("default");
        assert_eq!(image.size, [6, 6]);
    }

    #[test]
    fn the_art_folder_sits_inside_the_config_folder() {
        let dir = art_dir_in(Path::new("/scratch/config"));
        assert_eq!(dir, Path::new("/scratch/config/mr-wizzy/art"));
        assert_eq!(art_stem(MascotState::Concerned), "concerned");
    }
}
