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

/// The proved launch bytes and a different end-of-session file mean the
/// same for every critical setting. `home` is the HOME the launched
/// RetroArch was given, if known.
pub(super) fn equivalent(launch: &[u8], end: &[u8], home: Option<&Path>) -> Result<(), String> {
    let launch = critical(launch, home).map_err(|e| format!("launch settings: {e}"))?;
    if launch.get("config_save_on_exit").map(String::as_str) != Some("true") {
        return Err(
            "the launch settings did not ask RetroArch to save them on exit, so no change is expected"
                .into(),
        );
    }
    let end = critical(end, home).map_err(|e| format!("settings at exit: {e}"))?;
    for key in CRITICAL {
        match (launch.get(*key), end.get(*key)) {
            (None, None) => {}
            (Some(_), None) | (None, Some(_)) => {
                return Err(format!("{key} is missing from one of the two files"));
            }
            (Some(a), Some(b)) if a != b => return Err(format!("{key} changed")),
            _ => {}
        }
    }
    Ok(())
}

/// One value for everything a settings file says that decides save
/// provenance (S4, owner 2026-12-04): the SHA-256 of its critical settings
/// in one form, apart from `config_save_on_exit` (which decides only whether
/// RetroArch rewrites the file). Two files with the same value differ only in
/// settings unrelated to where saves go, how they are named, which cheats,
/// overrides, remaps and core options load, and where the core looks for
/// files. `None` when the file cannot be read with certainty (see
/// `critical`): such a file is only ever its exact bytes.
pub(super) fn effective(bytes: &[u8], home: Option<&Path>) -> Option<String> {
    use sha2::{Digest, Sha256};
    let found = critical(bytes, home).ok()?;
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
        let value = if PATHS.contains(&key) {
            path(key, value, home)?
        } else {
            value.to_string()
        };
        if found.insert(key.to_string(), value).is_some() {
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

#[cfg(test)]
#[path = "settings_check/tests.rs"]
mod tests;
