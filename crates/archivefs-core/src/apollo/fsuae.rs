//! FS-UAE: which picture styles this installation can show, and the exact
//! FS-UAE options for each.
//!
//! FS-UAE 3.x reads options given as `--name=value` after its configuration
//! file and lets them override that file for this run only, so the person's
//! own FS-UAE configuration is never edited. Shaders are named by file stem
//! from the set the installation ships (`share/fs-uae/shaders/*.shader`,
//! packed inside `fs-uae.dat` in the official builds); APOLLO only offers a
//! style when every shader it needs is present in *this* installation.
//! The option names and every shader used below were checked against
//! FS-UAE 3.1.66 by screenshots of a real game (APOLLO slice 1 evidence).

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::presets::VisualPreset;

/// Entries read from `fs-uae.dat` at most (the 3.1.66 file has ~1,800).
const MAX_DAT_ENTRIES: usize = 20_000;
/// `fs-uae.dat` larger than this is not inspected.
const MAX_DAT_BYTES: u64 = 64 * 1024 * 1024;
const SHADER_PREFIX: &str = "share/fs-uae/shaders/";
/// The shader value that switches any configured shader off for one run.
pub const NO_SHADER: &str = "none";

/// What APOLLO knows about one FS-UAE installation's picture support.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FsUaeDisplayCapabilities {
    /// Shader names (file stems) the installation ships.
    pub shaders: BTreeSet<String>,
    /// Where the shader list came from, or `None` when it could not be read
    /// (then only styles that need no shader are offered).
    pub source: Option<PathBuf>,
}

impl FsUaeDisplayCapabilities {
    pub fn has_shader(&self, name: &str) -> bool {
        self.shaders.contains(name)
    }
}

/// One FS-UAE option, as passed on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsUaeOption {
    pub key: &'static str,
    pub value: &'static str,
}

impl FsUaeOption {
    const fn new(key: &'static str, value: &'static str) -> Self {
        Self { key, value }
    }

    pub fn argument(&self) -> OsString {
        OsString::from(format!("--{}={}", self.key, self.value))
    }
}

/// Why a style cannot be shown by this installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsUaeUnsupported {
    pub missing_shader: &'static str,
}

impl std::fmt::Display for FsUaeUnsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "this FS-UAE installation does not include the \"{}\" shader",
            self.missing_shader
        )
    }
}

/// The shader each style needs, if any.
fn required_shader(preset: VisualPreset) -> Option<&'static str> {
    match preset {
        VisualPreset::Original | VisualPreset::ModernRetro => None,
        VisualPreset::Balanced => Some("sharp-bilinear"),
        VisualPreset::SmoothHd => Some("super-xbr-3p"),
        VisualPreset::CartoonHd => Some("xbrz4x"),
        VisualPreset::ClassicCrt => Some("crt"),
    }
}

/// The exact FS-UAE options for `preset`, or why this installation cannot
/// show it. Every style keeps the Amiga's correct picture shape
/// (`keep_aspect=1`) and switches off whatever the others turn on, so the
/// result never depends on what the person's own configuration had set.
/// Every style crops the unused border around the game (`zoom=auto`) so
/// the game fills a modern screen at that same correct shape.
pub fn fsuae_preset_options(
    preset: VisualPreset,
    capabilities: &FsUaeDisplayCapabilities,
) -> Result<Vec<FsUaeOption>, FsUaeUnsupported> {
    if let Some(shader) = required_shader(preset)
        && !capabilities.has_shader(shader)
    {
        return Err(FsUaeUnsupported {
            missing_shader: shader,
        });
    }
    // FS-UAE 3.1.66 treats an empty `--shader=` as "not given", so a shader
    // in the person's own configuration would stay on. A name no shader has
    // ("none") overrides it: FS-UAE logs "Shader not found: none" and draws
    // without one (checked by screenshot against a configuration that sets
    // `shader = crt`).
    let shader = required_shader(preset).unwrap_or(NO_SHADER);
    let (filter, scanlines) = match preset {
        VisualPreset::Original => ("nearest", "0"),
        VisualPreset::ModernRetro => ("nearest", "1"),
        // Shaders do their own sampling; linear keeps their output smooth.
        VisualPreset::Balanced
        | VisualPreset::SmoothHd
        | VisualPreset::CartoonHd
        | VisualPreset::ClassicCrt => ("linear", "0"),
    };
    let mut options = vec![
        FsUaeOption::new("keep_aspect", "1"),
        FsUaeOption::new("texture_filter", filter),
        FsUaeOption::new("shader", shader),
        FsUaeOption::new("scanlines", scanlines),
        FsUaeOption::new("zoom", "auto"),
    ];
    if preset == VisualPreset::ModernRetro {
        options.push(FsUaeOption::new("scanlines_dark", "25"));
        options.push(FsUaeOption::new("scanlines_light", "5"));
    }
    Ok(options)
}

/// Each style with whether this installation can show it.
pub fn fsuae_supported_presets(
    capabilities: &FsUaeDisplayCapabilities,
) -> Vec<(VisualPreset, Result<(), FsUaeUnsupported>)> {
    VisualPreset::ALL
        .iter()
        .map(|preset| {
            (
                *preset,
                fsuae_preset_options(*preset, capabilities).map(|_| ()),
            )
        })
        .collect()
}

/// The command-line arguments for `preset`, appended after the
/// configuration file argument.
pub fn fsuae_preset_arguments(
    preset: VisualPreset,
    capabilities: &FsUaeDisplayCapabilities,
) -> Result<Vec<OsString>, FsUaeUnsupported> {
    Ok(fsuae_preset_options(preset, capabilities)?
        .iter()
        .map(FsUaeOption::argument)
        .collect())
}

/// Reads which shaders the FS-UAE installation behind `executable` ships.
/// Read-only and bounded; an unreadable installation yields no shaders.
pub fn detect_fsuae_capabilities(executable: &Path) -> FsUaeDisplayCapabilities {
    for data_dir in data_dir_candidates(executable) {
        let loose = data_dir.join("shaders");
        if let Some(shaders) = loose_shaders(&loose) {
            return FsUaeDisplayCapabilities {
                shaders,
                source: Some(loose),
            };
        }
        let dat = data_dir.join("fs-uae.dat");
        if let Some(shaders) = dat_shaders(&dat) {
            return FsUaeDisplayCapabilities {
                shaders,
                source: Some(dat),
            };
        }
    }
    FsUaeDisplayCapabilities::default()
}

/// `<prefix>/share/fs-uae` for a native `<prefix>/bin/fs-uae`, and the
/// application's own files for a Flatpak export
/// (`.../exports/bin/<app id>` -> `.../app/<app id>/current/active/files`).
fn data_dir_candidates(executable: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let resolved = fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());
    for path in [executable, resolved.as_path()] {
        let Some(bin) = path.parent() else { continue };
        if let Some(prefix) = bin.parent() {
            candidates.push(prefix.join("share/fs-uae"));
        }
        if bin.ends_with("exports/bin")
            && let (Some(root), Some(app_id)) =
                (bin.parent().and_then(Path::parent), path.file_name())
        {
            candidates.push(
                root.join("app")
                    .join(app_id)
                    .join("current/active/files/share/fs-uae"),
            );
        }
    }
    candidates.dedup();
    candidates
}

fn loose_shaders(dir: &Path) -> Option<BTreeSet<String>> {
    let entries = fs::read_dir(dir).ok()?;
    let shaders: BTreeSet<String> = entries
        .filter_map(|entry| entry.ok())
        .take(MAX_DAT_ENTRIES)
        .filter_map(|entry| shader_stem(&entry.file_name().to_string_lossy()))
        .collect();
    (!shaders.is_empty()).then_some(shaders)
}

fn dat_shaders(dat: &Path) -> Option<BTreeSet<String>> {
    let metadata = fs::metadata(dat).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_DAT_BYTES {
        return None;
    }
    let archive = zip::ZipArchive::new(fs::File::open(dat).ok()?).ok()?;
    if archive.len() > MAX_DAT_ENTRIES {
        return None;
    }
    let shaders: BTreeSet<String> = archive
        .file_names()
        .filter_map(|name| {
            let name = name.ok()?;
            let rest = name.strip_prefix(SHADER_PREFIX)?;
            if rest.contains('/') {
                return None;
            }
            shader_stem(rest)
        })
        .collect();
    (!shaders.is_empty()).then_some(shaders)
}

fn shader_stem(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".shader")?;
    (!stem.is_empty()
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
    .then(|| stem.to_string())
}

/// The arguments for one launch: the game's remembered style, else the
/// system default, mapped onto this installation. Never blocks a launch:
/// anything that cannot be read or shown is logged and skipped, and the
/// emulator then uses its own settings.
pub fn fsuae_launch_display_arguments(
    store: &Path,
    platform_id: &str,
    game_key: Option<&str>,
    executable: &Path,
) -> Vec<OsString> {
    let file = match super::store::load_display_presets_at(store) {
        Ok(file) => file,
        Err(error) => {
            log::warn!("APOLLO: picture styles not applied: {error}");
            return Vec::new();
        }
    };
    let Some((choice, _)) = super::store::effective_display_choice(
        &file,
        super::FSUAE_EMULATOR_ID,
        platform_id,
        game_key,
    ) else {
        return Vec::new();
    };
    let Some(preset) = choice.preset else {
        return Vec::new();
    };
    match fsuae_preset_arguments(preset, &detect_fsuae_capabilities(executable)) {
        Ok(arguments) => arguments,
        Err(unsupported) => {
            log::warn!(
                "APOLLO: \"{}\" picture style skipped: {unsupported}",
                preset.label()
            );
            Vec::new()
        }
    }
}

/// [`fsuae_launch_display_arguments`] with EmuWiz's own settings file.
pub fn fsuae_default_launch_display_arguments(
    platform_id: &str,
    game_key: Option<&str>,
    executable: &Path,
) -> Vec<OsString> {
    match super::store::default_display_presets_path() {
        Ok(store) => fsuae_launch_display_arguments(&store, platform_id, game_key, executable),
        Err(error) => {
            log::warn!("APOLLO: picture styles not applied: {error}");
            Vec::new()
        }
    }
}
