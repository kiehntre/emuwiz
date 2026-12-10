//! APOLLO picture styles for standalone MAME (Arcade, Neo Geo).
//!
//! A style is turned into MAME's own command-line options for one launch:
//! `-video bgfx -bgfx_screen_chains <chain>`. Nothing is written: not
//! `mame.ini`, not any MAME folder, not a session copy. "Use my emulator's own
//! settings" simply adds no options, and Undo only changes EmuWiz's own
//! remembered choice. A style whose screen chain this MAME installation does
//! not ship is never offered, and a remembered one that stops being available
//! is skipped (the game then plays with the person's own settings).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::presets::VisualPreset;
use super::store::{
    DisplayChoiceSource, default_display_presets_path, effective_display_choice,
    load_display_presets_at,
};

/// The emulator id used for MAME choices, matching the launch adapter id.
pub const MAME_EMULATOR_ID: &str = "mame";

/// Where MAME installations keep their bundled screen chains, relative to a
/// data folder. Only fixed, well-known places are read; nothing is searched.
const CHAIN_FOLDERS: &[&str] = &[
    "/usr/share/games/mame/bgfx/chains",
    "/usr/share/mame/bgfx/chains",
    "/usr/local/share/mame/bgfx/chains",
    "/var/lib/flatpak/app/org.mamedev.MAME/current/active/files/share/mame/bgfx/chains",
];

/// The bundled screen chains, in preference order, that show each style.
/// A chain name is its JSON path under `bgfx/chains` without `.json`.
fn chain_candidates(preset: VisualPreset) -> &'static [&'static str] {
    match preset {
        VisualPreset::Original => &["unfiltered"],
        VisualPreset::Balanced => &["default"],
        VisualPreset::SmoothHd => &["xbr/xbr-lv2-fast", "xbr/xbr-lv2-noblend"],
        VisualPreset::CartoonHd => &["hqx/hq4x", "hqx/hq3x"],
        VisualPreset::ClassicCrt => &["crt-geom-deluxe", "crt-geom"],
        VisualPreset::ModernRetro => &["hlsl"],
    }
}

/// Which screen chains one MAME installation ships.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MameDisplayCapabilities {
    /// The folder the chains were read from, when one was found.
    pub source: Option<PathBuf>,
    /// Chain names present, e.g. `crt-geom` or `xbr/xbr-lv2-fast`.
    pub chains: Vec<String>,
}

impl MameDisplayCapabilities {
    /// Reads the chains of the installation `executable` belongs to (its own
    /// `bgfx` folder first, then the well-known system places).
    pub fn discover(executable: Option<&Path>) -> Self {
        let mut folders: Vec<PathBuf> = Vec::new();
        if let Some(parent) = executable.and_then(Path::parent) {
            folders.push(parent.join("bgfx/chains"));
        }
        folders.extend(CHAIN_FOLDERS.iter().map(PathBuf::from));
        folders
            .into_iter()
            .find_map(|folder| Self::read_folder(&folder))
            .unwrap_or_default()
    }

    /// Reads one chains folder (two levels: files and one folder deep).
    pub fn read_folder(folder: &Path) -> Option<Self> {
        let mut chains = Vec::new();
        for entry in std::fs::read_dir(folder).ok()?.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                for inner in std::fs::read_dir(&path).ok()?.flatten() {
                    let inner_name = inner.file_name().to_string_lossy().into_owned();
                    if let Some(stem) = inner_name.strip_suffix(".json") {
                        chains.push(format!("{name}/{stem}"));
                    }
                }
            } else if let Some(stem) = name.strip_suffix(".json") {
                chains.push(stem.to_string());
            }
        }
        chains.sort();
        (!chains.is_empty()).then(|| Self {
            source: Some(folder.to_path_buf()),
            chains,
        })
    }

    /// The chain that shows `preset` here, or why it can't be shown.
    pub fn support(&self, preset: VisualPreset) -> Result<&'static str, String> {
        chain_candidates(preset)
            .iter()
            .copied()
            .find(|chain| self.chains.iter().any(|have| have == chain))
            .ok_or_else(|| {
                format!(
                    "{} needs a screen chain this MAME installation does not include",
                    preset.label()
                )
            })
    }

    /// The styles this installation can show.
    pub fn supported(&self) -> Vec<VisualPreset> {
        VisualPreset::ALL
            .into_iter()
            .filter(|preset| self.support(*preset).is_ok())
            .collect()
    }
}

/// MAME's own artwork search path as the person has it (`artpath` in their
/// `mame.ini`), else MAME's default, which is the relative folder `artwork`.
pub fn user_artpath(ini_text: Option<&str>) -> String {
    ini_text
        .and_then(|text| {
            text.lines().find_map(|line| {
                let line = line.trim();
                let rest = line.strip_prefix("artpath")?;
                // Whole key only (not `artpath_x`): a space or tab must follow.
                rest.starts_with([' ', '\t'])
                    .then(|| rest.trim().trim_matches('"').to_string())
                    .filter(|value| !value.is_empty())
            })
        })
        .unwrap_or_else(|| "artwork".to_string())
}

/// The launch-only options for `preset`. Pure: writes nothing.
///
/// A packaged MAME looks for `bgfx` and `artwork` relative to wherever it was
/// started, so the installation's own folders are named explicitly, and the
/// person's own artwork path is kept in front of the bundled one.
pub fn style_arguments(
    preset: VisualPreset,
    capabilities: &MameDisplayCapabilities,
    user_artpath: &str,
) -> Result<Vec<OsString>, String> {
    let chain = capabilities.support(preset)?;
    let bgfx = capabilities
        .source
        .as_deref()
        .and_then(Path::parent)
        .ok_or("this MAME's bgfx folder is unknown")?;
    let mut artpath = OsString::from(user_artpath);
    if let Some(artwork) = bgfx.parent().map(|share| share.join("artwork"))
        && artwork.is_dir()
    {
        artpath.push(";");
        artpath.push(artwork);
    }
    Ok(vec![
        OsString::from("-video"),
        OsString::from("bgfx"),
        OsString::from("-bgfx_path"),
        bgfx.as_os_str().to_os_string(),
        OsString::from("-artpath"),
        artpath,
        OsString::from("-bgfx_screen_chains"),
        OsString::from(chain),
    ])
}

/// What was added to a launch, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMameStyle {
    pub preset: VisualPreset,
    pub source: DisplayChoiceSource,
}

/// Adds the remembered style for this game (else for its system) to `arguments`,
/// at the front so the machine name stays last. Never blocks Play: anything
/// unreadable or unsupported is logged and the arguments are left as they are.
pub fn apply_remembered_mame_style(
    store: &Path,
    platform_id: &str,
    game_key: &str,
    executable: &Path,
    arguments: &mut Vec<OsString>,
) -> Option<AppliedMameStyle> {
    if !store.exists() {
        return None;
    }
    let file = match load_display_presets_at(store) {
        Ok(file) => file,
        Err(error) => {
            log::warn!("APOLLO: MAME picture style not applied: {error}");
            return None;
        }
    };
    let (choice, source) =
        effective_display_choice(&file, MAME_EMULATOR_ID, platform_id, Some(game_key))?;
    let preset = choice.preset?;
    let capabilities = MameDisplayCapabilities::discover(Some(executable));
    let ini_text = std::env::var_os("HOME")
        .map(|home| Path::new(&home).join(".mame/mame.ini"))
        .and_then(|ini| std::fs::read_to_string(ini).ok());
    match style_arguments(preset, &capabilities, &user_artpath(ini_text.as_deref())) {
        Ok(extra) => {
            arguments.splice(0..0, extra);
            Some(AppliedMameStyle { preset, source })
        }
        Err(error) => {
            log::warn!("APOLLO: MAME picture style not applied: {error}");
            None
        }
    }
}

/// [`apply_remembered_mame_style`] against EmuWiz's own saved choices.
pub fn apply_saved_mame_style(
    platform_id: &str,
    game_key: &str,
    executable: &Path,
    arguments: &mut Vec<OsString>,
) -> Option<AppliedMameStyle> {
    let store = default_display_presets_path().ok()?;
    apply_remembered_mame_style(&store, platform_id, game_key, executable, arguments)
}

#[cfg(test)]
mod tests;
