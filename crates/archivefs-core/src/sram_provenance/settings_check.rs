//! Whether the RetroArch settings file a session was started with still says
//! the same about everything that decides save provenance, after RetroArch
//! itself rewrote it on exit.
//!
//! Owner 2026-12-03 (Option B): the full SHA-256 proof at launch stays. At
//! session end an identical file passes. A different file passes only when
//! the proved file asked RetroArch to save its settings on exit, every line
//! still parses, and every provenance-critical setting below has the same
//! meaning as at launch. RetroArch's own rewrite sorts the settings, drops
//! comments and writes paths under HOME as `~/…`; those are accepted. A
//! changed, missing, duplicated or ambiguous critical setting is refused.
//!
//! Owner 2026-12-04: RetroArch's normal save-on-exit behaviour must keep
//! working. A setting a file leaves out means what RetroArch itself uses for
//! it, which its first rewrite then writes out. Those values are not assumed
//! or built in: they are [`Defaults`] measured from the selected RetroArch
//! installation itself (owner 2026-12-04: every installed version, future
//! updates included, without a new EmuWiz), see `defaults_probe`. A
//! left-out setting is compared as the measured value; one that comes back
//! with any other value is refused. Without a measurement, a left-out
//! setting stays refused (conservative protection).
//!
//! Game, core and executable identity are not settings-file values: they are
//! the launch's own proved objects, re-proved at the end by the capture
//! itself. `libretro_path` is deliberately absent, because RetroArch writes
//! the core it just ran there, which legitimately differs from the person's
//! last core.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Settings that decide where saves go, whether cheats load and from where,
/// and which overrides, remaps and core options apply.
pub(super) const CRITICAL: &[&str] = &[
    // Save destinations and how they are named.
    "savefile_directory",
    "savestate_directory",
    "savefiles_in_content_dir",
    "savestates_in_content_dir",
    "sort_savefiles_enable",
    "sort_savefiles_by_content_enable",
    "sort_savestates_enable",
    "sort_savestates_by_content_enable",
    "block_sram_overwrite",
    "savestate_auto_load",
    "savestate_auto_save",
    "save_file_compression",
    "savestate_file_compression",
    // Cheat loading.
    "cheat_database_path",
    "apply_cheats_after_load",
    "apply_cheats_after_toggle",
    // Overrides, remaps, core options and where the core looks for files.
    "auto_overrides_enable",
    "auto_remaps_enable",
    "game_specific_options",
    "global_core_options",
    "core_options_path",
    "rgui_config_directory",
    "input_remapping_directory",
    "libretro_directory",
    "libretro_info_path",
    "system_directory",
    "systemfiles_in_content_dir",
    // The rewrite itself.
    "config_save_on_exit",
];

/// Critical settings whose values are paths.
const PATHS: &[&str] = &[
    "savefile_directory",
    "savestate_directory",
    "cheat_database_path",
    "core_options_path",
    "rgui_config_directory",
    "input_remapping_directory",
    "libretro_directory",
    "libretro_info_path",
    "system_directory",
];

/// What one RetroArch installation uses for every critical setting a
/// settings file leaves out: its own first rewrite of a settings file that
/// names none of them (`defaults_probe`). Values are kept as RetroArch wrote
/// them, paths under the HOME it ran with as `~/…`, so they hold for the
/// person's own HOME. A critical setting the rewrite leaves out (RetroArch
/// writes no empty `core_options_path`) is its empty value.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Defaults(BTreeMap<String, String>);

impl Defaults {
    /// The defaults in RetroArch's rewrite `bytes` of a settings file that
    /// named no critical setting, made with `measured_home` as its HOME.
    /// Refuses a file RetroArch did not rewrite (no `config_save_on_exit`),
    /// one that cannot be read with certainty, a relative path, and any
    /// value naming the disposable folder other than as `~/`.
    pub(super) fn from_rewrite(bytes: &[u8], measured_home: &Path) -> Result<Self, String> {
        let raw = values(bytes)?;
        if !raw.contains_key("config_save_on_exit") {
            return Err("RetroArch did not write its settings back".into());
        }
        let home = measured_home.to_string_lossy();
        let home = home.trim_end_matches('/');
        let mut found = BTreeMap::new();
        for key in CRITICAL {
            let value = raw.get(*key).cloned().unwrap_or_default();
            let value = if PATHS.contains(key) && !value.is_empty() {
                if let Some(rest) = value.strip_prefix(home).filter(|r| r.starts_with('/')) {
                    format!("~{rest}")
                } else if value.contains(home) {
                    return Err(format!("{key} names the measuring folder"));
                } else if value == "~" || value.starts_with("~/") || value.starts_with('/') {
                    value
                } else {
                    return Err(format!("{key} is not a full path"));
                }
            } else {
                value
            };
            found.insert((*key).to_string(), value);
        }
        Ok(Self(found))
    }

    /// The same for a launch whose RetroArch keeps its own folder in
    /// `config_folder` (`$XDG_CONFIG_HOME/retroarch`) rather than where it
    /// was measured (`~/.config/retroarch`): RetroArch places every default
    /// folder inside its own folder, so each measured folder moves with it.
    /// A folder default measured anywhere else is not known for this launch
    /// and is left out, as all are when `config_folder` is not a full path.
    pub(super) fn in_config_folder(mut self, config_folder: &Path) -> Self {
        const MEASURED: &str = "~/.config/retroarch";
        let folder = config_folder.to_string_lossy();
        let folder = folder.trim_end_matches('/');
        let usable = config_folder.is_absolute() && !folder.is_empty();
        self.0 = self
            .0
            .into_iter()
            .filter_map(|(key, value)| {
                if !PATHS.contains(&key.as_str()) || value.is_empty() {
                    return Some((key, value));
                }
                let rest = value
                    .strip_prefix(MEASURED)
                    .filter(|rest| rest.is_empty() || rest.starts_with('/'))?;
                usable.then(|| (key, format!("{folder}{rest}")))
            })
            .collect();
        self
    }
}

/// The proved launch bytes and a different end-of-session file mean the
/// same for every critical setting. `home` is the HOME the launched
/// RetroArch was given, if known; `defaults` the selected installation's
/// measured [`Defaults`], if any.
pub(super) fn equivalent(
    launch: &[u8],
    end: &[u8],
    home: Option<&Path>,
    defaults: Option<&Defaults>,
) -> Result<(), String> {
    let launch = critical(launch, home).map_err(|e| format!("launch settings: {e}"))?;
    let launch = with_defaults(launch, defaults, home);
    if launch.get("config_save_on_exit").map(String::as_str) != Some("true") {
        return Err(
            "the launch settings did not ask RetroArch to save them on exit, so no change is expected"
                .into(),
        );
    }
    let end = critical(end, home).map_err(|e| format!("settings at exit: {e}"))?;
    let end = with_defaults(end, defaults, home);
    for key in CRITICAL {
        match (launch.get(*key), end.get(*key)) {
            (None, None) => {}
            (Some(_), None) | (None, Some(_)) => {
                return Err(format!(
                    "{key} was left out and this RetroArch's own value for it is not known"
                ));
            }
            (Some(a), Some(b)) if a != b => return Err(format!("{key} changed")),
            _ => {}
        }
    }
    Ok(())
}

/// `found` with every critical setting it leaves out given the installation's
/// measured value, where that is known and readable for `home`.
fn with_defaults(
    mut found: BTreeMap<String, String>,
    defaults: Option<&Defaults>,
    home: Option<&Path>,
) -> BTreeMap<String, String> {
    let Some(defaults) = defaults else {
        return found;
    };
    for (key, value) in &defaults.0 {
        if found.contains_key(key) {
            continue;
        }
        let value = if PATHS.contains(&key.as_str()) {
            match path(key, value, home) {
                Ok(value) => value,
                Err(_) => continue,
            }
        } else {
            value.clone()
        };
        found.insert(key.clone(), value);
    }
    found
}

/// One value for everything a settings file says that decides save
/// provenance (S4, owner 2026-12-04): the SHA-256 of its critical settings
/// in one form, apart from `config_save_on_exit` (which decides only whether
/// RetroArch rewrites the file). Two files with the same value differ only in
/// settings unrelated to where saves go, how they are named, which cheats,
/// overrides, remaps and core options load, and where the core looks for
/// files. `None` when the file cannot be read with certainty (see
/// `critical`): such a file is only ever its exact bytes.
///
/// A left-out setting counts as the installation's measured value for it
/// (owner 2026-12-04), so a file and RetroArch's own rewrite of it on exit
/// have the same value; `defaults` is as for [`equivalent`].
pub(super) fn effective(
    bytes: &[u8],
    home: Option<&Path>,
    defaults: Option<&Defaults>,
) -> Option<String> {
    use sha2::{Digest, Sha256};
    let found = with_defaults(critical(bytes, home).ok()?, defaults, home);
    let mut hash = Sha256::new();
    hash.update(b"emuwiz effective save settings v1\n");
    for (key, value) in found
        .iter()
        .filter(|(key, _)| *key != "config_save_on_exit")
    {
        // Keys are setting names and values hold no newline (one line each).
        hash.update(key.as_bytes());
        hash.update(b"=");
        hash.update(value.as_bytes());
        hash.update(b"\n");
    }
    Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Every critical setting in a RetroArch settings file, with paths in one
/// form. Refuses what RetroArch would read differently or that cannot be
/// read with certainty: included files, unparsable lines, a critical
/// setting given twice, and paths that are relative or need an unknown HOME.
fn critical(bytes: &[u8], home: Option<&Path>) -> Result<BTreeMap<String, String>, String> {
    values(bytes)?
        .into_iter()
        .map(|(key, value)| {
            let value = if PATHS.contains(&key.as_str()) {
                path(&key, &value, home)?
            } else {
                value
            };
            Ok((key, value))
        })
        .collect()
}

/// Every critical setting in a RetroArch settings file as written, under the
/// same refusals as [`critical`].
fn values(bytes: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let mut found = BTreeMap::new();
    for raw in bytes.split(|b| *b == b'\n') {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let trimmed = raw.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with(b"#include") || trimmed.starts_with(b"#reference") {
            return Err("it includes another settings file".into());
        }
        if trimmed.starts_with(b"#") {
            continue;
        }
        let Some(eq) = trimmed.iter().position(|b| *b == b'=') else {
            return Err("a line is not a setting".into());
        };
        let key = trimmed[..eq].trim_ascii();
        if key.is_empty() || !key.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
            return Err("a line is not a setting".into());
        }
        let key = std::str::from_utf8(key).expect("ASCII");
        if !CRITICAL.contains(&key) {
            continue;
        }
        let value = std::str::from_utf8(trimmed[eq + 1..].trim_ascii())
            .map_err(|_| format!("{key} is not readable text"))?;
        let value = match value.strip_prefix('"') {
            Some(rest) => rest
                .strip_suffix('"')
                .filter(|inner| !inner.contains('"'))
                .ok_or_else(|| format!("{key} has an unclosed or doubled quote"))?,
            None if value.is_empty() || value.contains(char::is_whitespace) => {
                return Err(format!("{key} has no clear value"));
            }
            None => value,
        };
        if found.insert(key.to_string(), value.to_string()).is_some() {
            return Err(format!("{key} is given more than once"));
        }
    }
    Ok(found)
}

/// One form for a path setting: `~` expanded against the launched HOME,
/// trailing separators removed. Empty (RetroArch's own default) stays empty.
fn path(key: &str, value: &str, home: Option<&Path>) -> Result<String, String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let expanded: PathBuf = if value == "~" || value.starts_with("~/") {
        let home = home
            .filter(|h| h.is_absolute())
            .ok_or_else(|| format!("{key} is relative to a home folder that is not known"))?;
        home.join(value.trim_start_matches('~').trim_start_matches('/'))
    } else {
        PathBuf::from(value)
    };
    if !expanded.is_absolute() {
        return Err(format!("{key} is not a full path"));
    }
    let text = expanded.to_string_lossy();
    let trimmed = text.trim_end_matches('/');
    Ok(if trimmed.is_empty() {
        "/".into()
    } else {
        trimmed.into()
    })
}

/// RetroArch's own rewrites of `defaults_probe::PROBE_SETTINGS`, measured on
/// 2026-12-04 from the two installations on the test machine (critical
/// settings and two others, verbatim; ledger
/// 2026-12-04-aio/c2-save-safety/retroarch-defaults-measured).
#[cfg(test)]
pub(super) const MEASURED_NATIVE_1_21_0: &str = "\
apply_cheats_after_load = \"false\"
apply_cheats_after_toggle = \"false\"
auto_overrides_enable = \"true\"
auto_remaps_enable = \"true\"
block_sram_overwrite = \"false\"
cheat_database_path = \"~/.config/retroarch/cheats\"
config_save_on_exit = \"true\"
core_options_path = \"\"
game_specific_options = \"true\"
global_core_options = \"false\"
input_remapping_directory = \"~/.config/retroarch/config/remaps\"
libretro_directory = \"~/.config/retroarch/cores\"
libretro_info_path = \"~/.config/retroarch/cores\"
menu_driver = \"rgui\"
rgui_config_directory = \"~/.config/retroarch/config\"
save_file_compression = \"false\"
savefile_directory = \"~/.config/retroarch/saves\"
savefiles_in_content_dir = \"false\"
savestate_auto_load = \"false\"
savestate_auto_save = \"false\"
savestate_directory = \"~/.config/retroarch/states\"
savestate_file_compression = \"true\"
savestates_in_content_dir = \"false\"
sort_savefiles_by_content_enable = \"false\"
sort_savefiles_enable = \"true\"
sort_savestates_by_content_enable = \"false\"
sort_savestates_enable = \"true\"
system_directory = \"~/.config/retroarch/system\"
systemfiles_in_content_dir = \"false\"
video_driver = \"null\"
";
#[cfg(test)]
pub(super) const MEASURED_FLATPAK_1_22_2: &str = "\
apply_cheats_after_load = \"false\"
apply_cheats_after_toggle = \"false\"
auto_overrides_enable = \"true\"
auto_remaps_enable = \"true\"
block_sram_overwrite = \"false\"
cheat_database_path = \"~/.var/app/org.libretro.RetroArch/config/retroarch/cheats\"
config_save_on_exit = \"true\"
core_options_path = \"\"
game_specific_options = \"true\"
global_core_options = \"false\"
input_remapping_directory = \"~/.var/app/org.libretro.RetroArch/config/retroarch/config/remaps\"
libretro_directory = \"~/.var/app/org.libretro.RetroArch/config/retroarch/cores\"
libretro_info_path = \"~/.var/app/org.libretro.RetroArch/config/retroarch/cores\"
menu_driver = \"rgui\"
rgui_config_directory = \"~/.var/app/org.libretro.RetroArch/config/retroarch/config\"
save_file_compression = \"false\"
savefile_directory = \"~/.var/app/org.libretro.RetroArch/config/retroarch/saves\"
savefiles_in_content_dir = \"false\"
savestate_auto_load = \"false\"
savestate_auto_save = \"false\"
savestate_directory = \"~/.var/app/org.libretro.RetroArch/config/retroarch/states\"
savestate_file_compression = \"true\"
savestates_in_content_dir = \"false\"
sort_savefiles_by_content_enable = \"false\"
sort_savefiles_enable = \"true\"
sort_savestates_by_content_enable = \"false\"
sort_savestates_enable = \"true\"
system_directory = \"~/.var/app/org.libretro.RetroArch/config/retroarch/system\"
systemfiles_in_content_dir = \"false\"
video_driver = \"null\"
";
/// The defaults in one of the measured rewrites above.
#[cfg(test)]
pub(super) fn measured(rewrite: &str) -> Defaults {
    Defaults::from_rewrite(
        rewrite.as_bytes(),
        Path::new("/tmp/emuwiz-retroarch-defaults-x"),
    )
    .unwrap()
}

#[cfg(test)]
#[path = "settings_check/tests.rs"]
mod tests;
