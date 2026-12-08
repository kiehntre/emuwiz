//! Emulators: one tile per emulator with its version, status and game
//! systems, and one clear action. This is the view model only; it reads the
//! existing lifecycle projections and decides nothing about launching,
//! installing or updating (those stay with the existing pages and core).

use archivefs_core::emulator_lifecycle::{EmulatorLifecycleProjection, LifecycleState};
use archivefs_core::launch::platform_map::platforms_for_standalone_adapter;
use eframe::egui;

use super::App;
use super::routes::{FeatureFamily, Route, Section, family_children};
use crate::ui::components::{
    ActionStyle, StatusTone, action_button, card, collapsible_section, status_badge,
};
use crate::ui::theme;

/// What a person needs to know at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum TileStatus {
    Ready,
    UpdateAvailable,
    ChooseInstall,
    NeedsSetup,
    NotInstalled,
}

impl TileStatus {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::UpdateAvailable => "Update available",
            Self::ChooseInstall => "Choose which install",
            Self::NeedsSetup => "Needs setup",
            Self::NotInstalled => "Not installed",
        }
    }

    pub(super) fn is_installed(self) -> bool {
        self != Self::NotInstalled
    }
}

/// The one button a tile leads with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TileAction {
    SetUp,
    Check,
}

impl TileAction {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::SetUp => "Set up",
            Self::Check => "Check",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EmulatorTile {
    pub id: String,
    pub name: String,
    pub version: Option<String>,
    pub status: TileStatus,
    /// Game systems EmuWiz plays with this emulator (empty when it plays
    /// through a shared adapter such as RetroArch cores).
    pub systems: Vec<String>,
    pub installs: usize,
    pub primary: TileAction,
    /// Picture styles (APOLLO) exist for this emulator.
    pub has_presets: bool,
}

/// Where "Set up", "Check" and "Settings" lead: the existing emulator page,
/// which keeps every per-emulator control and safeguard.
const DETAIL: Route = Route::Section(Section::Emulators);

fn tone(status: TileStatus) -> StatusTone {
    match status {
        TileStatus::Ready => StatusTone::Success,
        TileStatus::UpdateAvailable | TileStatus::ChooseInstall => StatusTone::Info,
        TileStatus::NeedsSetup => StatusTone::Warning,
        TileStatus::NotInstalled => StatusTone::Pending,
    }
}

/// How many tiles fit across `width` at a comfortable minimum tile width.
pub(super) fn columns_for(width: f32, min_tile: f32, gap: f32) -> usize {
    if width <= min_tile {
        return 1;
    }
    (((width + gap) / (min_tile + gap)).floor() as usize).max(1)
}

/// "Dolphin, GameCube, Wii" style summary; long lists are cut with a count.
fn systems_text(systems: &[String]) -> Option<String> {
    if systems.is_empty() {
        return None;
    }
    let shown: Vec<&str> = systems.iter().take(4).map(String::as_str).collect();
    let more = systems.len().saturating_sub(shown.len());
    Some(if more > 0 {
        format!("{} +{more} more", shown.join(", "))
    } else {
        shown.join(", ")
    })
}

enum Intent {
    Open(Route),
}

fn show_tile(ui: &mut egui::Ui, tile: &EmulatorTile, intent: &mut Option<Intent>) {
    card(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.heading(&tile.name);
            status_badge(ui, tile.status.label(), tone(tile.status));
        });
        if let Some(version) = &tile.version {
            ui.label(egui::RichText::new(format!("Version {version}")).weak());
        }
        match systems_text(&tile.systems) {
            Some(text) => ui.label(format!("Plays: {text}")),
            None => ui.label(egui::RichText::new("Plays games through its own settings").weak()),
        };
        ui.add_space(theme::SPACE_SM);
        ui.horizontal_wrapped(|ui| {
            if action_button(ui, tile.primary.label(), ActionStyle::Primary, true)
                .on_hover_text(
                    "Opens this emulator's setup and checks. Nothing changes until you confirm.",
                )
                .clicked()
            {
                *intent = Some(Intent::Open(DETAIL));
            }
            if tile.status.is_installed()
                && action_button(ui, "Settings", ActionStyle::Secondary, true).clicked()
            {
                *intent = Some(Intent::Open(DETAIL));
            }
            if tile.has_presets
                && action_button(ui, "Presets", ActionStyle::Secondary, true)
                    .on_hover_text("Picture styles and graphics options for this emulator.")
                    .clicked()
            {
                *intent = Some(Intent::Open(Route::Tool(
                    super::routes::ToolPage::ProfileSettings,
                )));
            }
        });
        if tile.installs > 1 {
            ui.label(egui::RichText::new(format!("{} installations found", tile.installs)).small());
        }
    });
}

impl App {
    /// The Emulators destination: every emulator as a tile with its status,
    /// version and game systems, and one clear action each. The full
    /// per-emulator setup stays on the existing emulator page.
    pub(super) fn emulator_centre(&mut self, ui: &mut egui::Ui) {
        let tiles = match &self.environment {
            Some(environment) => tiles(&environment.lifecycle),
            None => Vec::new(),
        };
        let mut intent = None;
        if self.environment.is_none() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking which emulators are installed…");
            });
        }
        let (installed, rest): (Vec<_>, Vec<_>) =
            tiles.iter().partition(|t| t.status.is_installed());
        let attention = installed
            .iter()
            .filter(|t| !matches!(t.status, TileStatus::Ready))
            .count();
        if !installed.is_empty() {
            let text = if attention == 0 {
                format!("{} emulators installed and ready.", installed.len())
            } else {
                format!(
                    "{} emulators installed; {attention} need attention.",
                    installed.len()
                )
            };
            ui.label(egui::RichText::new(text).size(18.0));
            ui.add_space(theme::SPACE_SM);
        }
        let gap = theme::SPACE_MD;
        let columns = columns_for(ui.available_width(), 360.0, gap);
        let width =
            ((ui.available_width() - gap * (columns as f32 - 1.0)) / columns as f32).max(200.0);
        for row in installed.chunks(columns) {
            ui.horizontal_top(|ui| {
                for tile in row {
                    ui.allocate_ui(egui::vec2(width, 0.0), |ui| {
                        ui.set_width(width);
                        show_tile(ui, tile, &mut intent);
                    });
                }
            });
            ui.add_space(gap);
        }
        if !rest.is_empty() {
            collapsible_section(
                ui,
                "emulator_centre_not_installed",
                &format!("Not installed ({})", rest.len()),
                false,
                |ui| {
                    for row in rest.chunks(columns) {
                        ui.horizontal_top(|ui| {
                            for tile in row {
                                ui.allocate_ui(egui::vec2(width, 0.0), |ui| {
                                    ui.set_width(width);
                                    show_tile(ui, tile, &mut intent);
                                });
                            }
                        });
                        ui.add_space(gap);
                    }
                },
            );
        }
        ui.add_space(theme::SPACE_SM);
        // Every shortcut the old overview offered stays reachable.
        collapsible_section(
            ui,
            "emulator_centre_more",
            "More emulator tools",
            false,
            |ui| {
                for action in family_children(FeatureFamily::Emulators) {
                    ui.horizontal_wrapped(|ui| {
                        if action_button(ui, action.label, ActionStyle::Secondary, true).clicked() {
                            intent = Some(Intent::Open(action.route.clone()));
                        }
                        ui.label(egui::RichText::new(action.description).weak());
                    });
                }
            },
        );
        if let Some(Intent::Open(route)) = intent {
            self.go(route);
        }
    }
}

const PRESET_EMULATORS: &[&str] = &["retroarch", "fs-uae", "pcsx2"];

/// A person-facing name; unknown ids are shown capitalised, never raw.
pub(super) fn display_name(id: &str) -> String {
    match id {
        "pcsx2" => "PCSX2".into(),
        "retroarch" => "RetroArch".into(),
        "fs-uae" => "FS-UAE".into(),
        "duckstation" => "DuckStation".into(),
        "ppsspp" => "PPSSPP".into(),
        "rpcs3" => "RPCS3".into(),
        "mame" => "MAME".into(),
        "dolphin" => "Dolphin".into(),
        "xemu" => "xemu".into(),
        other => {
            let mut chars = other.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
    }
}

pub(super) fn tile_status(
    state: LifecycleState,
    installs: usize,
    has_selection: bool,
    stale_selected: bool,
) -> TileStatus {
    if installs == 0 {
        return TileStatus::NotInstalled;
    }
    if stale_selected {
        return TileStatus::NeedsSetup;
    }
    if installs > 1 && !has_selection {
        return TileStatus::ChooseInstall;
    }
    match state {
        LifecycleState::Broken | LifecycleState::InstalledUnsupportedVersion => {
            TileStatus::NeedsSetup
        }
        LifecycleState::InstalledUpdateAvailable => TileStatus::UpdateAvailable,
        _ => TileStatus::Ready,
    }
}

/// Tiles for every emulator, installed ones first, then by name.
pub(super) fn tiles(projections: &[EmulatorLifecycleProjection]) -> Vec<EmulatorTile> {
    let mut out: Vec<EmulatorTile> = projections
        .iter()
        .map(|p| {
            let status = tile_status(
                p.state,
                p.installations.len(),
                p.selected.is_some(),
                p.stale_selected,
            );
            let chosen = p
                .installations
                .iter()
                .find(|i| i.selected)
                .or_else(|| p.installations.first());
            EmulatorTile {
                id: p.emulator_id.clone(),
                name: display_name(&p.emulator_id),
                version: chosen.and_then(|i| i.version.version.clone()),
                status,
                systems: platforms_for_standalone_adapter(&p.emulator_id)
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
                installs: p.installations.len(),
                primary: if matches!(status, TileStatus::Ready | TileStatus::UpdateAvailable) {
                    TileAction::Check
                } else {
                    TileAction::SetUp
                },
                has_presets: status.is_installed()
                    && PRESET_EMULATORS.contains(&p.emulator_id.as_str()),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        (!a.status.is_installed(), a.name.to_lowercase())
            .cmp(&(!b.status.is_installed(), b.name.to_lowercase()))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(state: LifecycleState, n: usize, sel: bool, stale: bool) -> TileStatus {
        tile_status(state, n, sel, stale)
    }

    #[test]
    fn status_follows_the_existing_lifecycle_rules() {
        use LifecycleState::*;
        assert_eq!(s(Missing, 0, false, false), TileStatus::NotInstalled);
        assert_eq!(s(InstalledCurrent, 1, true, false), TileStatus::Ready);
        assert_eq!(
            s(InstalledUpdateAvailable, 1, true, false),
            TileStatus::UpdateAvailable
        );
        assert_eq!(
            s(InstalledCurrent, 2, false, false),
            TileStatus::ChooseInstall
        );
        assert_eq!(s(InstalledCurrent, 2, true, false), TileStatus::Ready);
        assert_eq!(s(InstalledCurrent, 1, true, true), TileStatus::NeedsSetup);
        assert_eq!(s(Broken, 1, true, false), TileStatus::NeedsSetup);
    }

    #[test]
    fn tiles_fill_the_width_without_going_below_a_readable_size() {
        assert_eq!(columns_for(300.0, 360.0, 12.0), 1);
        assert_eq!(columns_for(1000.0, 360.0, 12.0), 2);
        assert_eq!(columns_for(1700.0, 360.0, 12.0), 4);
        assert_eq!(columns_for(0.0, 360.0, 12.0), 1);
    }

    #[test]
    fn long_system_lists_are_cut_with_a_count() {
        let many: Vec<String> = (1..=6).map(|n| format!("S{n}")).collect();
        assert_eq!(systems_text(&many).unwrap(), "S1, S2, S3, S4 +2 more");
        assert_eq!(systems_text(&many[..2]).unwrap(), "S1, S2");
        assert!(systems_text(&[]).is_none());
    }

    #[test]
    fn names_are_for_people() {
        assert_eq!(display_name("pcsx2"), "PCSX2");
        assert_eq!(display_name("fs-uae"), "FS-UAE");
        assert_eq!(display_name("flycast"), "Flycast");
    }

    #[test]
    fn installed_emulators_lead_and_only_installed_restylable_ones_offer_presets() {
        use archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection;
        let mk = |id: &str, state| EmulatorLifecycleProjection {
            schema_version: 1,
            emulator_id: id.into(),
            state,
            selected: None,
            stale_selected: false,
            installations: Vec::new(),
        };
        let all = tiles(&[
            mk("zzz", LifecycleState::Missing),
            mk("pcsx2", LifecycleState::Missing),
        ]);
        assert!(
            all.iter()
                .all(|t| !t.has_presets && t.primary == TileAction::SetUp)
        );
        assert_eq!(all[0].name, "PCSX2");
    }
}
