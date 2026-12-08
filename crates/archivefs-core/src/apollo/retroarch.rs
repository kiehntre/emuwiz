//! RetroArch: which picture styles this installation can show, and the
//! launch arguments for each.
//!
//! Nothing here edits RetroArch's own files. A style is handed to one launch
//! as:
//!
//! * `--set-shader <preset>`: a shader preset the person's RetroArch already
//!   has, for this run only (RetroArch keeps shaders in preset files and
//!   saves one only when the person asks it to in its menu);
//! * `--appendconfig <file>`: an EmuWiz-owned file with the Amiga's correct
//!   picture shape (`aspect_ratio_index`, "Core provided") and
//!   `config_save_on_exit = "false"`. RetroArch otherwise writes appended
//!   values back into the person's `retroarch.cfg`
//!   (`docs/research/RETROARCH_APPENDCONFIG_PERSISTENCE_TEST.md`, test 2:
//!   the base file stayed byte-identical with this guard; APOLLO repeated the
//!   check against a copy of a real configuration that saves on exit).
//!
//! A style is offered only when the shader preset it needs exists in this
//! installation, in the shader language its video driver uses. The shader
//! choices were checked by same-frame screenshots of real Amiga games in
//! RetroArch 1.22.2 with the PUAE core (APOLLO slice 1 evidence).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::presets::VisualPreset;

/// RetroArch's "Core provided" aspect ratio (`ASPECT_RATIO_CORE` in
/// `gfx/video_defines.h`, RetroArch 1.22): the shape the core reports, which
/// for Amiga cores is the real display's shape.
pub const CORE_PROVIDED_ASPECT_INDEX: &str = "22";

/// The shader language a RetroArch video driver loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderLanguage {
    Slang,
    Glsl,
}

impl ShaderLanguage {
    fn folder(self) -> &'static str {
        match self {
            Self::Slang => "shaders_slang",
            Self::Glsl => "shaders_glsl",
        }
    }

    /// The language `video_driver` loads; `None` for drivers without shader
    /// presets (then no style that needs one is offered).
    pub fn for_driver(driver: &str) -> Option<Self> {
        match driver.to_ascii_lowercase().as_str() {
            "vulkan" | "glcore" | "d3d10" | "d3d11" | "d3d12" | "metal" => Some(Self::Slang),
            "gl" => Some(Self::Glsl),
            _ => None,
        }
    }
}

/// Shader presets for each style, most preferred first, relative to the
/// language folder. Several names cover the layouts different shader pack
/// releases use.
fn preset_candidates(preset: VisualPreset, language: ShaderLanguage) -> &'static [&'static str] {
    use ShaderLanguage::{Glsl, Slang};
    use VisualPreset::*;
    match (preset, language) {
        (Original, Slang) => &["nearest.slangp"],
        (Original, Glsl) => &["nearest.glslp"],
        (Balanced, Slang) => &[
            "pixel-art-scaling/sharp-bilinear-simple.slangp",
            "interpolation/sharp-bilinear-simple.slangp",
        ],
        (Balanced, Glsl) => &[
            "interpolation/sharp-bilinear-simple.glslp",
            "pixel-art-scaling/sharp-bilinear-simple.glslp",
        ],
        (SmoothHd, Slang) => &[
            "edge-smoothing/xbr/super-xbr.slangp",
            "xbr/super-xbr.slangp",
        ],
        (SmoothHd, Glsl) => &[
            "xbr/super-xbr-6p.glslp",
            "edge-smoothing/xbr/super-xbr.glslp",
        ],
        (CartoonHd, Slang) => &[
            "edge-smoothing/xbrz/xbrz-freescale.slangp",
            "xbrz/xbrz-freescale.slangp",
        ],
        (CartoonHd, Glsl) => &[
            "xbrz/xbrz-freescale.glslp",
            "edge-smoothing/xbrz/xbrz-freescale.glslp",
        ],
        (ClassicCrt, Slang) => &["crt/crt-geom.slangp"],
        (ClassicCrt, Glsl) => &["crt/crt-geom.glslp"],
        (ModernRetro, Slang) => &[
            "pixel-art-scaling/sharp-bilinear-scanlines.slangp",
            "interpolation/sharp-bilinear-scanlines.slangp",
        ],
        (ModernRetro, Glsl) => &[
            "interpolation/sharp-bilinear-scanlines.glslp",
            "pixel-art-scaling/sharp-bilinear-scanlines.glslp",
        ],
    }
}

/// What APOLLO knows about one RetroArch installation's picture support.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RetroArchDisplayCapabilities {
    /// The configured video driver, when it could be read.
    pub video_driver: Option<String>,
    pub language: Option<ShaderLanguage>,
    /// The shader preset found for each style this installation can show.
    pub presets: BTreeMap<VisualPreset, PathBuf>,
}

/// Why a style cannot be shown by this installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetroArchUnsupported {
    NoShaderDriver { driver: Option<String> },
    MissingPreset { wanted: &'static str },
}

impl std::fmt::Display for RetroArchUnsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoShaderDriver { driver: Some(d) } => {
                write!(
                    f,
                    "RetroArch's \"{d}\" video driver does not load shader presets"
                )
            }
            Self::NoShaderDriver { driver: None } => {
                write!(f, "RetroArch's video driver could not be read")
            }
            Self::MissingPreset { wanted } => {
                write!(
                    f,
                    "this RetroArch does not include the \"{wanted}\" shader preset"
                )
            }
        }
    }
}

impl RetroArchDisplayCapabilities {
    pub fn support(&self, preset: VisualPreset) -> Result<&Path, RetroArchUnsupported> {
        let Some(language) = self.language else {
            return Err(RetroArchUnsupported::NoShaderDriver {
                driver: self.video_driver.clone(),
            });
        };
        self.presets
            .get(&preset)
            .map(PathBuf::as_path)
            .ok_or(RetroArchUnsupported::MissingPreset {
                wanted: preset_candidates(preset, language)[0],
            })
    }
}

/// The last value `key` has in a `retroarch.cfg` text.
pub fn config_value<'a>(config: &'a str, key: &str) -> Option<&'a str> {
    config
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .filter(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim().trim_matches('"'))
        .next_back()
}

/// Shader folders to look in: the configured one (as discovery resolved
/// it), then the usual system-wide and Flatpak locations.
fn shader_roots(configured: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = configured.into_iter().map(Path::to_path_buf).collect();
    for fixed in [
        "/usr/share/libretro/shaders",
        "/usr/local/share/libretro/shaders",
    ] {
        roots.push(PathBuf::from(fixed));
    }
    roots.dedup();
    roots
}

/// Reads which styles this RetroArch can show: its video driver from the
/// real settings file (read-only, bounded, never followed through a link)
/// and which shader presets exist. Nothing is written.
pub fn detect_retroarch_capabilities(
    real_config: &Path,
    configured_shader_dir: Option<&Path>,
) -> RetroArchDisplayCapabilities {
    let (text, _) = crate::launch::cheat_runtime_retroarch::read_seed_config(real_config);
    // RetroArch's default video driver on Linux builds is "gl".
    let video_driver = text.as_deref().map(|text| {
        config_value(text, "video_driver")
            .unwrap_or("gl")
            .to_string()
    });
    let language = video_driver.as_deref().and_then(ShaderLanguage::for_driver);
    let mut presets = BTreeMap::new();
    if let Some(language) = language {
        let roots = shader_roots(configured_shader_dir);
        for preset in VisualPreset::ALL {
            let found = preset_candidates(preset, language).iter().find_map(|rel| {
                roots.iter().find_map(|root| {
                    // Either the folder holding `shaders_slang`, or that
                    // language folder itself.
                    [root.join(language.folder()).join(rel), root.join(rel)]
                        .into_iter()
                        .find(|p| is_regular_file(p))
                })
            });
            if let Some(path) = found {
                presets.insert(preset, path);
            }
        }
    }
    RetroArchDisplayCapabilities {
        video_driver,
        language,
        presets,
    }
}

fn is_regular_file(path: &Path) -> bool {
    // A preset reached through a link (a shader pack symlinked into place)
    // is fine to name: RetroArch only reads it.
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// The launch-owned settings RetroArch adds for every style.
pub fn appended_settings() -> String {
    format!(
        "# Written by EmuWiz (APOLLO picture styles) for the launch that names it.\n\
         # Your own retroarch.cfg is not changed.\n\
         config_save_on_exit = \"false\"\n\
         aspect_ratio_index = \"{CORE_PROVIDED_ASPECT_INDEX}\"\n"
    )
}

/// The arguments for `preset`, given the settings file already written by
/// [`write_appended_settings`]. Existing `--appendconfig` arguments are
/// kept: RetroArch joins several files with `|`.
pub fn add_retroarch_display_arguments(
    arguments: &mut Vec<OsString>,
    shader_preset: &Path,
    appended: &Path,
) {
    let position = arguments.iter().position(|a| a == "--appendconfig");
    match position.and_then(|i| arguments.get_mut(i + 1)) {
        Some(existing) => {
            let mut joined = existing.clone();
            joined.push("|");
            joined.push(appended.as_os_str());
            *existing = joined;
        }
        None => {
            arguments.push("--appendconfig".into());
            arguments.push(appended.as_os_str().to_owned());
        }
    }
    arguments.push("--set-shader".into());
    arguments.push(shader_preset.as_os_str().to_owned());
}

/// Writes [`appended_settings`] to EmuWiz's own data folder (atomically,
/// replacing only that EmuWiz file) and returns its path.
pub fn write_appended_settings(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join("retroarch-picture-style.cfg");
    crate::atomic_write_text(&path, &appended_settings()).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Adds the remembered style for this game (else the system default) to a
/// plain RetroArch Play command. Never blocks a launch: anything that cannot
/// be read, shown or written is logged and the launch uses RetroArch's own
/// settings.
pub fn apply_remembered_retroarch_style(
    store: &Path,
    output_dir: &Path,
    platform_id: &str,
    game_key: Option<&str>,
    real_config: &Path,
    configured_shader_dir: Option<&Path>,
    arguments: &mut Vec<OsString>,
) -> Option<VisualPreset> {
    let file = match super::store::load_display_presets_at(store) {
        Ok(file) => file,
        Err(error) => {
            log::warn!("APOLLO: picture styles not applied: {error}");
            return None;
        }
    };
    let (choice, _) = super::store::effective_display_choice(
        &file,
        super::RETROARCH_EMULATOR_ID,
        platform_id,
        game_key,
    )?;
    let preset = choice.preset?;
    let capabilities = detect_retroarch_capabilities(real_config, configured_shader_dir);
    let shader = match capabilities.support(preset) {
        Ok(path) => path.to_path_buf(),
        Err(why) => {
            log::warn!(
                "APOLLO: \"{}\" picture style skipped: {why}",
                preset.label()
            );
            return None;
        }
    };
    let appended = match write_appended_settings(output_dir) {
        Ok(path) => path,
        Err(error) => {
            log::warn!("APOLLO: picture style not applied: {error}");
            return None;
        }
    };
    add_retroarch_display_arguments(arguments, &shader, &appended);
    Some(preset)
}

/// One discovered RetroArch installation and what it can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetroArchInstallDisplay {
    pub config: PathBuf,
    pub shader_dir: Option<PathBuf>,
    pub capabilities: RetroArchDisplayCapabilities,
}

/// Discovers the RetroArch profile Play would use (read-only, local
/// folders) and what it can show. For the interface's worker thread.
pub fn discover_retroarch_display(
    profile: crate::emulator_environment::retroarch::ProfileRef,
) -> Option<RetroArchInstallDisplay> {
    use crate::emulator_environment::retroarch::{
        DiscoveryEnvironment, PathPurpose, discover_retroarch_environment,
    };
    let report = discover_retroarch_environment(
        &crate::emulator_environment::HostReadOnlyFilesystem,
        &DiscoveryEnvironment::from_process_environment(),
    )
    .ok()?;
    let found = report
        .profiles
        .iter()
        .find(|p| p.profile_kind == profile.profile_kind && p.scope == profile.scope)?;
    let real = |path: &crate::emulator_environment::EncodedPath| {
        (!path.lossy).then(|| PathBuf::from(&path.display))
    };
    let config = real(&found.config_file.path)?;
    let shader_dir = found
        .paths
        .iter()
        .find(|p| p.purpose == PathPurpose::Shaders)
        .and_then(|p| p.resolved_path.as_ref())
        .and_then(real);
    let capabilities = detect_retroarch_capabilities(&config, shader_dir.as_deref());
    Some(RetroArchInstallDisplay {
        config,
        shader_dir,
        capabilities,
    })
}
