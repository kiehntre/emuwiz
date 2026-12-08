//! Emulators: one tile per emulator with its version, status and game
//! systems, and one clear action. This is the view model only; it reads the
//! existing lifecycle projections and decides nothing about launching,
//! installing or updating (those stay with the existing pages and core).

use archivefs_core::emulator_lifecycle::{EmulatorLifecycleProjection, LifecycleState};
use archivefs_core::launch::platform_map::platforms_for_standalone_adapter;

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

/// Emulators APOLLO can restyle today.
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
