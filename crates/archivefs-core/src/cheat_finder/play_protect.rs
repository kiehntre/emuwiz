//! Stage B (owner, 2026-12-02): before RetroArch starts with cheats, the
//! game's existing saves and save states are kept as pre-cheat snapshots
//! (`save_library::pre_cheat`, CHRONOS: the shared save snapshots, verified,
//! listed and restored with Undo on the Saves page). If any of that
//! fails, the launch does not start with cheats; the page explains why and
//! offers Play without cheats.
//!
//! - Only the files RetroArch would use for this game are backed up: in the
//!   launch's own save and state folders (flat, or sorted by core or by
//!   content folder), named after the launched file.
//! - An unchanged save is not kept again: the newest pre-cheat snapshot that
//!   still verifies and matches the save is reused.
//! - Nothing is restored automatically: progress made with cheats is kept.
//! - A game with no save yet has nothing to protect; the launch goes on.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::persistent_state_inventory::StateEmulator;
use crate::save_library::pre_cheat;
use crate::save_library::storage::Guard;
use crate::save_snapshots::tree_restore::safety::QuiescenceProvider;
use crate::save_snapshots::{SaveArtifactType, SaveLocation};

/// The most save files one launch backs up (a game has a handful).
pub const MAX_FILES: usize = 64;

/// What was protected before a launch with cheats.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Protection {
    /// Saves kept now.
    pub made: usize,
    /// Saves already kept, unchanged since (verified).
    pub reused: usize,
}

impl Protection {
    /// One line for the page.
    pub fn summary(&self) -> String {
        let n = self.made + self.reused;
        if n == 0 {
            return "No save for this game yet, so there was nothing to back up.".into();
        }
        format!(
            "Your save{} for this game {} backed up first ({} new, {} unchanged since the last \
             backup). Restore it any time from the Saves page.",
            if n == 1 { "" } else { "s" },
            if n == 1 { "was" } else { "were" },
            self.made,
            self.reused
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
/// in one named after the content's folder. Sorted.
///
/// Fails closed, so a launch is never protected only in part: a matching
/// name that is not a plain file (a symlink, a folder...), a save folder
/// that exists but cannot be read, more than [`MAX_FILES`] matches, or a
/// game name that is not valid UTF-8. A folder that does not exist simply
/// holds no saves.
pub fn save_files(
    save_dir: &Path,
    state_dir: &Path,
    core_library_name: &str,
    content: &Path,
) -> Result<Vec<PathBuf>, String> {
    let Some(stem) = content.file_stem().and_then(|s| s.to_str()) else {
        return Err(format!(
            "the name of {} is not plain text, so its saves cannot be found safely",
            content.display()
        ));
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
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(format!("{} could not be read: {e}", dir.display()));
                }
            };
            for e in entries {
                let e = e.map_err(|e| format!("{} could not be read: {e}", dir.display()))?;
                let name = e.file_name();
                let Some(name) = name.to_str() else { continue };
                if !is_save_name(name, stem) {
                    continue;
                }
                // DirEntry::file_type does not follow a symlink.
                if !e.file_type().is_ok_and(|t| t.is_file()) {
                    return Err(format!(
                        "{} is a link or not a plain file, so it cannot be backed up safely",
                        e.path().display()
                    ));
                }
                found.insert(e.path());
                if found.len() > MAX_FILES {
                    return Err(format!(
                        "more than {MAX_FILES} saves and states match this game, more than \
                         EmuWiz backs up at once"
                    ));
                }
            }
        }
    }
    Ok(found.into_iter().collect())
}

/// The kind of save a file is, for its snapshot.
pub fn artifact_type(file: &Path) -> SaveArtifactType {
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.contains(".state") {
        SaveArtifactType::SaveState
    } else {
        SaveArtifactType::Sram
    }
}

/// Keeps every file (CHRONOS's pre-cheat snapshots on the shared save
/// snapshots, listed and restored with Undo on the Saves page), reusing an
/// unchanged one. `locate` gives the Saves page's own location for a file
/// (production: `pre_cheat::location_for_path`). Any failure is an error naming the file: the launch must
/// not start with cheats.
pub fn protect(
    files: &[PathBuf],
    game_sha256: &str,
    platform: Option<String>,
    root: &Path,
    guard: &Guard,
    observer: &dyn QuiescenceProvider,
    locate: &dyn Fn(&Path, SaveArtifactType) -> Result<SaveLocation, String>,
) -> Result<Protection, String> {
    let identity = format!("LooseRomSha256:{game_sha256}");
    let mut done = Protection::default();
    for file in files {
        // The Saves page's own description of this save (CHRONOS:
        // `pre_cheat::location_for_path`), so its Restore is offered there.
        let location = locate(file, artifact_type(file))
            .map_err(|why| format!("{} could not be backed up: {why}", file.display()))?;
        match pre_cheat::protect(
            StateEmulator::RetroArch,
            &location,
            &identity,
            platform.clone(),
            root,
            guard,
            observer,
        )
        .map_err(|why| format!("{} could not be backed up: {why}", file.display()))?
        {
            pre_cheat::Protection::NothingToProtect => {}
            pre_cheat::Protection::Reused(_) => done.reused += 1,
            pre_cheat::Protection::Made(_) => done.made += 1,
        }
    }
    Ok(done)
}

#[cfg(test)]
#[path = "play_protect/tests.rs"]
mod tests;
