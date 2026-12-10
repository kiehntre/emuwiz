//! Deterministic, local Mr Wizzy guidance for native v2.
//!
//! Guidance is a projection of evidence already held by the page. It never
//! probes the network, invents a state, or opens a modal interaction.
//!
//! There is exactly one engine, in the `guidance/` submodules:
//!
//! * [`model`]: the typed vocabulary (categories, levels, topics, the six mascot
//!   states, pages, offered actions, typed facts and evidence);
//! * [`script`]: the authored-script schema and its message templates;
//! * [`catalogue`]: the authored scripts (the 42 designed scripts, and the 35
//!   messages the pre-engine implementation shipped, unchanged);
//! * [`select`]: pure, deterministic selection and provenance;
//! * [`exposure`]: the in-memory repeat/suppression model.
//!
//! This file keeps the page-facing surface (`GuidanceContext`, `GuidancePage`,
//! `GuidanceState`, [`show`]) and the egui rendering. It does not choose
//! anything itself. Phase 1 is backend-only: placement, layout, actions and
//! exposure are not wired into any page yet, so what a page shows is exactly what
//! it showed before, now selected by the engine.

use crate::ui::theme;
use eframe::egui;

#[cfg(test)]
mod audit;
mod catalogue;
mod evidence;
#[cfg(test)]
mod evidence_coverage;
#[cfg(test)]
mod evidence_tests;
mod exposure;
mod model;
mod script;
mod select;
#[cfg(test)]
mod tests;

pub(super) use model::{GuidanceCategory, GuidanceContext, GuidancePage, MascotState};

/// Project the selected catalogue row without probing a file during rendering.
pub(super) fn add_selected_game(context: &mut GuidanceContext, game: &super::library::Game) {
    use archivefs_core::launch::{
        CanonicalIdentityStatus, EvidenceFreshness, canonical_identity_for_saved_report,
    };
    context.evidence.launch_identity_verified = Some(game.identified);
    let identity = game.dat_exact.is_none().then(|| {
        game.archive
            .identity_report
            .as_ref()
            .map(|report| {
                canonical_identity_for_saved_report(
                    report,
                    EvidenceFreshness::from_stored_health(&game.archive.last_known_health),
                )
                .0
            })
            .unwrap_or(CanonicalIdentityStatus::Unknown)
    });
    context.evidence.facts.extend(
        evidence::GameGuidanceEvidence {
            game_selected: Some(true),
            identity,
            ..Default::default()
        }
        .facts(),
    );
    if game.known_missing() {
        context.evidence.blocker = Some("The last scan could not find this game file.".into());
    } else if let Some(why) = game.not_here() {
        context.evidence.blocker = Some(format!("{why}. The game may still be there."));
    }
}

/// The Cheat Finder page is shown: its read-only explanation applies.
pub(super) fn add_cheat_finder(context: &mut GuidanceContext) {
    context.evidence.facts.extend(
        evidence::CheatGuidanceEvidence {
            finder_open: true,
            ..Default::default()
        }
        .facts(),
    );
}

impl GuidanceCategory {
    fn label(self) -> &'static str {
        match self {
            Self::Tip => "Tip",
            Self::Explain => "Explain",
            Self::WhyBlocked => "Why this is blocked",
            Self::Success => "Ready",
            Self::Warning => "Warning",
            Self::EmptyState => "Nothing here yet",
        }
    }

    fn colour(self, blue: bool) -> egui::Color32 {
        if blue {
            return match self {
                Self::Tip | Self::Explain => theme::blue::ACCENT,
                Self::Success => theme::blue::OK,
                Self::WhyBlocked | Self::Warning => theme::blue::WARN,
                Self::EmptyState => theme::blue::DIM_TEXT,
            };
        }
        match self {
            Self::Tip | Self::Explain => theme::TEAL,
            Self::Success => theme::SUCCESS,
            Self::WhyBlocked | Self::Warning => theme::WARNING,
            Self::EmptyState => theme::SECONDARY_TEXT,
        }
    }
}

/// The guidance a page currently shows: the selected script's Quick message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GuidanceTip {
    pub(super) key: &'static str,
    pub(super) category: GuidanceCategory,
    pub(super) mascot: MascotState,
    pub(super) message: String,
}

/// Session state for guidance. Selection itself is stateless; the exposure model
/// (repeat suppression) is held here for the Phase 2 wiring and is not consulted
/// yet. What the person did with the slot this session is kept here: a hidden
/// message stays hidden, an opened explanation stays open.
#[derive(Debug, Default)]
pub(super) struct GuidanceState {
    #[allow(dead_code)]
    exposure: exposure::ExposureState,
    /// Messages the person hid with "Hide" this session.
    dismissed: std::collections::HashSet<&'static str>,
    /// Messages whose longer explanation is open.
    explained: std::collections::HashSet<&'static str>,
}

impl GuidanceState {
    /// The one message for this context, or `None` when no script applies (a hub,
    /// or a page with nothing to say, shows nothing). Pure: the same context gives
    /// the same answer regardless of what was shown before.
    pub(super) fn select(&mut self, context: &GuidanceContext) -> Option<GuidanceTip> {
        self.select_with_explanation(context).map(|(tip, _)| tip)
    }

    /// The message and, when the script has one, its longer explanation.
    fn select_with_explanation(
        &mut self,
        context: &GuidanceContext,
    ) -> Option<(GuidanceTip, Option<String>)> {
        let facts = context.evidence.facts();
        let selection = select::select(context.page, &facts)?;
        let item = selection.item(model::GuidanceLevel::Quick);
        let explanation = item
            .available_levels
            .contains(&model::GuidanceLevel::Explain)
            .then(|| selection.item(model::GuidanceLevel::Explain).message);
        Some((
            GuidanceTip {
                key: item.id,
                category: item.category,
                mascot: item.mascot,
                message: item.message,
            },
            explanation,
        ))
    }
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut GuidanceState, context: GuidanceContext) {
    let Some((selected, explanation)) = state.select_with_explanation(&context) else {
        return;
    };
    if state.dismissed.contains(selected.key) {
        return;
    }
    let colour = selected.category.colour(theme::blue_profile(ui));
    let open = state.explained.contains(selected.key);
    let mut toggle_explain = false;
    let mut hide = false;
    egui::Frame::new()
        .fill(colour.gamma_multiply(0.10))
        .stroke(egui::Stroke::new(1.0_f32, colour.gamma_multiply(0.55)))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                paint_face(ui, selected.mascot, FACE_SIZE, colour);
                ui.vertical(|ui| {
                    ui.strong(format!("Mr Wizzy · {}", selected.category.label()));
                    ui.add(egui::Label::new(&selected.message).wrap());
                    if open && let Some(text) = &explanation {
                        ui.add_space(theme::SPACE_XS);
                        ui.add(egui::Label::new(text).wrap());
                    }
                    ui.horizontal(|ui| {
                        if explanation.is_some()
                            && ui
                                .button(if open { "Show less" } else { "Explain" })
                                .clicked()
                        {
                            toggle_explain = true;
                        }
                        if ui
                            .button("Hide")
                            .on_hover_text("Hide this note for now. It can come back next time.")
                            .clicked()
                        {
                            hide = true;
                        }
                    });
                });
            });
        });
    if toggle_explain && !state.explained.remove(selected.key) {
        state.explained.insert(selected.key);
    }
    if hide {
        state.dismissed.insert(selected.key);
    }
}

/// Side of Mr Wizzy's face in the slot.
const FACE_SIZE: f32 = 56.0;

/// A small painted placeholder for the character while the final artwork is
/// chosen: hat, face, beard and an expression that follows the message's mood.
/// Painted, not bitmap, so it stays sharp at every scale.
fn paint_face(ui: &mut egui::Ui, mood: MascotState, size: f32, accent: egui::Color32) {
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

/// Page-authored explanation using the same approved Blue Mr Wizzy presentation.
/// The owning workflow supplies its own explicit-choice context, never an authority claim.
pub(super) fn show_tip(ui: &mut egui::Ui, selected: &GuidanceTip) {
    let colour = selected.category.colour(theme::blue_profile(ui));
    egui::Frame::new()
        .fill(colour.gamma_multiply(0.10))
        .stroke(egui::Stroke::new(1.0_f32, colour.gamma_multiply(0.55)))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                // Without this the first row keeps a button's height, leaving
                // a wider gap under it than between the other wrapped rows.
                ui.spacing_mut().interact_size.y = 0.0;
                ui.strong(format!("Mr Wizzy · {}", selected.category.label()));
                ui.label(&selected.message);
            });
        });
}
