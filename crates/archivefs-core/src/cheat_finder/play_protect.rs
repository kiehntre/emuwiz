//! Stage B (owner, 2026-12-02): before RetroArch starts with cheats, the
//! game's existing saves and save states are backed up through Save
//! Manager's own verified backups (`save_library::preserve`, CHRONOS), and
//! each backup is checked again before the launch may go on. If any of that
//! fails, the launch does not start with cheats; the page explains why and
//! offers Play without cheats.
//!
//! - Only the files RetroArch would use for this game are backed up: in the
//!   launch's own save and state folders (flat, or sorted by core or by
//!   content folder), named after the launched file.
//! - An unchanged save is not backed up again: the newest pre-cheat backup of
//!   the same file with the same size and SHA-256, still intact, is reused.
//! - Nothing is restored automatically: progress made with cheats is kept.
//!   Save Manager lists these backups ("Pre-cheat backup"), and restoring one
//!   goes through Save Manager's restore with Undo.
//! - A game with no save yet has nothing to protect; the launch goes on.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::save_library::preserve::{self, BackedUpFile, Describe, SaveBackup};
use crate::save_library::storage::Guard;

use super::play_cheats::file_sha256;

/// Save Manager's label for these backups.
pub const PRE_CHEAT_WHAT: &str = "Pre-cheat backup";

/// The most save files one launch backs up (a game has a handful).
pub const MAX_FILES: usize = 64;

/// What was protected before a launch with cheats.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Protection {
    /// New backups made now.
    pub made: Vec<SaveBackup>,
    /// Earlier pre-cheat backups of the same, unchanged files, re-checked.
    pub reused: Vec<SaveBackup>,
}

impl Protection {
    /// One line for the page.
    pub fn summary(&self) -> String {
        let n = self.made.len() + self.reused.len();
        if n == 0 {
            return "No save for this game yet, so there was nothing to back up.".into();
        }
        format!(
            "Your save{} for this game {} backed up first ({} new, {} unchanged since the last \
             backup). Restore it any time from Save Manager.",
            if n == 1 { "" } else { "s" },
            if n == 1 { "was" } else { "were" },
            self.made.len(),
            self.reused.len()
        )
    }
}

fn is_save_name(name: &str, stem: &str) -> bool {
    let Some(rest) = name.strip_prefix(stem) else {
        return false;
    };
    matches!(rest, ".srm" | ".rtc" | ".sav" | ".ldci")
        || rest.strip_prefix(".state").is_some_and(|tail| {
            tail.is_empty()
                || tail == ".auto"
                || (tail.len() <= 3 && tail.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// The save and state files RetroArch keeps for `content` under these
/// folders: flat, in a folder named after the core (`core_library_name`), or
/// in one named after the content's folder. Plain files only, sorted.
pub fn save_files(
    save_dir: &Path,
    state_dir: &Path,
    core_library_name: &str,
    content: &Path,
) -> Vec<PathBuf> {
    let Some(stem) = content.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let content_folder = content
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str());
    let mut found = BTreeSet::new();
    for base in [save_dir, state_dir] {
        let mut dirs = vec![base.to_path_buf()];
        for sub in [Some(core_library_name), content_folder]
            .into_iter()
            .flatten()
        {
            if !sub.is_empty() && !sub.contains('/') && sub != "." && sub != ".." {
                dirs.push(base.join(sub));
            }
        }
        for dir in dirs {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                let name = e.file_name();
                let Some(name) = name.to_str() else { continue };
                if is_save_name(name, stem)
                    && e.file_type().is_ok_and(|t| t.is_file())
                    && found.len() < MAX_FILES
                {
                    found.insert(e.path());
                }
            }
        }
    }
    found.into_iter().collect()
}

fn current(file: &Path) -> Result<BackedUpFile, String> {
    let size = fs::symlink_metadata(file)
        .map_err(|e| format!("{} could not be read: {e}", file.display()))?
        .len();
    Ok(BackedUpFile {
        name: file.file_name().map(PathBuf::from).unwrap_or_default(),
        size,
        sha256: file_sha256(file)?,
    })
}

/// Backs up (or reuses an unchanged, intact backup of) every file, and checks
/// each backup is intact. Any failure is an error naming the file: the
/// launch must not start with cheats.
pub fn protect(
    files: &[PathBuf],
    title: &str,
    emulator: &str,
    backup_root: &Path,
    save_folders: &[PathBuf],
    guard: &Guard,
) -> Result<Protection, String> {
    let earlier = if files.is_empty() {
        Vec::new()
    } else {
        preserve::list_backups(backup_root)
    };
    let mut done = Protection::default();
    for file in files {
        // Local storage only, checked before the file is read at all.
        guard
            .require_whole(file)
            .map_err(|e| format!("{} could not be backed up: {e}", file.display()))?;
        let now = current(file)?;
        let same = earlier.iter().find(|b| {
            b.source == *file && b.what == PRE_CHEAT_WHAT && !b.folder && b.files == [now.clone()]
        });
        if let Some(b) = same
            && preserve::check_backup(b, guard).is_ok_and(|c| c.intact)
        {
            done.reused.push(b.clone());
            continue;
        }
        let describe = Describe {
            what: PRE_CHEAT_WHAT.into(),
            emulator: emulator.into(),
            product_code: None,
            title: Some(title.into()),
        };
        let made = preserve::back_up(file, &describe, backup_root, save_folders, guard)
            .map_err(|e| format!("{} could not be backed up: {e}", file.display()))?;
        let check = preserve::check_backup(&made, guard)
            .map_err(|e| format!("the backup of {} could not be checked: {e}", file.display()))?;
        if !check.intact || made.files != [now] {
            return Err(format!(
                "the backup of {} did not match the save (it may have changed while it was \
                 copied)",
                file.display()
            ));
        }
        done.made.push(made);
    }
    Ok(done)
}

/// The exact folders the person's own RetroArch uses for `content` with this
/// core: `savefile_directory` / `savestate_directory` as discovery resolved
/// them for the profile of `real_config`, then RetroArch's own sorting (by
/// the content's folder first, then by the core's `library_name`). Fails
/// closed on anything that cannot be proven from the settings: an include,
/// a key set twice with different values, saves kept beside the game, an
/// unresolved folder.
pub fn play_saves(
    real_config: &Path,
    resolved_saves: Option<&Path>,
    resolved_states: Option<&Path>,
    core_library_name: &str,
    content: &Path,
) -> Result<crate::cheat_finder::retroarch_stdin::PlaySaves, String> {
    let text = fs::read_to_string(real_config)
        .map_err(|e| format!("RetroArch's settings could not be read: {e}"))?;
    let keys = settings(&text)?;
    let on = |key: &str| {
        keys.iter()
            .find(|(k, _)| k == key)
            .is_some_and(|(_, v)| matches!(v.to_ascii_lowercase().as_str(), "true" | "1"))
    };
    for key in ["savefiles_in_content_dir", "savestates_in_content_dir"] {
        if on(key) {
            return Err(format!(
                "RetroArch keeps saves beside the game (`{key}`); EmuWiz cannot protect them \
                 there"
            ));
        }
    }
    let content_folder = content
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .ok_or("the game's folder has no usable name")?;
    let fold = |base: Option<&Path>, what: &str, by_content: &str, by_core: &str| {
        let mut dir = base
            .filter(|b| b.is_absolute())
            .ok_or_else(|| format!("RetroArch's {what} folder is not set"))?
            .to_path_buf();
        if on(by_content) {
            dir.push(content_folder);
        }
        if on(by_core) {
            if core_library_name.is_empty()
                || core_library_name.contains('/')
                || core_library_name.starts_with('.')
            {
                return Err("the core's name cannot be a folder name".to_string());
            }
            dir.push(core_library_name);
        }
        Ok::<PathBuf, String>(dir)
    };
    Ok(crate::cheat_finder::retroarch_stdin::PlaySaves {
        saves: fold(
            resolved_saves,
            "save",
            "sort_savefiles_by_content_enable",
            "sort_savefiles_enable",
        )?,
        states: fold(
            resolved_states,
            "save-state",
            "sort_savestates_by_content_enable",
            "sort_savestates_enable",
        )?,
    })
}

/// `key = value` pairs, values unquoted. Refuses includes and a sorting or
/// save-place key set twice with different values.
fn settings(text: &str) -> Result<Vec<(String, String)>, String> {
    const WATCHED: [&str; 6] = [
        "savefiles_in_content_dir",
        "savestates_in_content_dir",
        "sort_savefiles_enable",
        "sort_savefiles_by_content_enable",
        "sort_savestates_enable",
        "sort_savestates_by_content_enable",
    ];
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("#include") || t.starts_with("#reference") {
            return Err(
                "RetroArch's settings include other files, so where saves go cannot be proven"
                    .into(),
            );
        }
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        let k = k.trim().to_string();
        let v = v.trim();
        let v = match v.strip_prefix('"').and_then(|r| r.split_once('"')) {
            Some((inner, _)) => inner.to_string(),
            None => v.split('#').next().unwrap_or("").trim().to_string(),
        };
        if let Some((_, old)) = out.iter().find(|(ok, _)| *ok == k) {
            if *old != v && WATCHED.contains(&k.as_str()) {
                return Err(format!("RetroArch's settings set `{k}` more than once"));
            }
            continue;
        }
        out.push((k, v));
    }
    Ok(out)
}

#[cfg(test)]
#[path = "play_protect/tests.rs"]
mod tests;
