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
    /// The exact pre-cheat snapshots (made and reused) that now hold this
    /// game's saves: what a cheat run's attestation names.
    pub snapshot_ids: Vec<String>,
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

/// Where RetroArch keeps a game's saves and states for one launch: its save
/// and state folders, plus the game's own folder for each kind its settings
/// keep beside the game (`savefiles_in_content_dir`,
/// `savestates_in_content_dir`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveFolders {
    pub saves: Vec<PathBuf>,
    pub states: Vec<PathBuf>,
    /// The game's own folder, when either kind is kept beside it.
    pub beside_game: Option<PathBuf>,
}

/// Whether any line of one RetroArch settings file turns on
/// `savefiles_in_content_dir` or `savestates_in_content_dir` (`None`: the
/// key is not set there). A file that includes others cannot be proved, nor
/// one that cannot be read.
pub fn content_dir_settings(path: &Path) -> Result<(Option<bool>, Option<bool>), String> {
    use std::io::Read;
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(1024 * 1024).read_to_string(&mut text))
        .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let (mut saves, mut states) = (None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("#include") || line.starts_with("#reference") {
            return Err(format!(
                "{} includes other settings files, so where saves go cannot be proved",
                path.display()
            ));
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"').to_ascii_lowercase();
        let on = Some(!matches!(value.as_str(), "false" | "0"));
        match key.trim() {
            "savefiles_in_content_dir" => saves = Some(saves == Some(true) || on == Some(true)),
            "savestates_in_content_dir" => states = Some(states == Some(true) || on == Some(true)),
            _ => {}
        }
    }
    Ok((saves, states))
}

/// The folders a launch's saves and states may go to: the save and state
/// folders, plus the game's folder for a kind that `real_config` or any
/// override file turns on beside the game. Deliberately a superset, never
/// last-wins: Play with cheats runs with overrides off (only the main
/// settings count), normal Play with them on, and searching one extra
/// folder only ever matches this game's own file names. RetroArch's default
/// keeps neither beside the game.
pub fn effective_save_folders(
    real_config: &Path,
    overrides: &[PathBuf],
    save_dir: &Path,
    state_dir: &Path,
    content: &Path,
) -> Result<SaveFolders, String> {
    let (mut saves_beside, mut states_beside) = (false, false);
    for file in std::iter::once(real_config).chain(overrides.iter().map(PathBuf::as_path)) {
        let (saves, states) = content_dir_settings(file)?;
        saves_beside |= saves == Some(true);
        states_beside |= states == Some(true);
    }
    let game_folder = content
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);
    let mut folders = SaveFolders {
        saves: vec![save_dir.to_path_buf()],
        states: vec![state_dir.to_path_buf()],
        beside_game: None,
    };
    if saves_beside || states_beside {
        let folder = game_folder.ok_or("the game's folder is not known")?;
        if saves_beside {
            folders.saves.push(folder.clone());
        }
        if states_beside {
            folders.states.push(folder.clone());
        }
        folders.beside_game = Some(folder);
    }
    Ok(folders)
}

/// The save and state files RetroArch keeps for `content` under these
/// folders: flat, in a folder named after the core (`core_library_name`), or
/// in one named after the content's folder. Sorted.
///
/// Fails closed: a matching name that is a link or not a plain file, a folder
/// that exists but cannot be read, or more than [`MAX_FILES`] matches is an
/// error, so a launch with cheats never goes ahead with a save left out.
pub fn save_files(
    folders: &SaveFolders,
    core_library_name: &str,
    content: &Path,
) -> Result<Vec<PathBuf>, String> {
    let Some(stem) = content.file_stem().and_then(|s| s.to_str()) else {
        return Err(format!("{} has no usable file name", content.display()));
    };
    let content_folder = content
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str());
    let mut found = BTreeSet::new();
    for base in folders.saves.iter().chain(&folders.states) {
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
                Err(e) => return Err(format!("{} could not be read: {e}", dir.display())),
            };
            for entry in entries {
                let e = entry.map_err(|e| format!("{} could not be read: {e}", dir.display()))?;
                let name = e.file_name();
                let Some(name) = name.to_str() else { continue };
                if !is_save_name(name, stem) {
                    continue;
                }
                let kind = e
                    .file_type()
                    .map_err(|err| format!("{} could not be checked: {err}", e.path().display()))?;
                if !kind.is_file() {
                    return Err(format!(
                        "{} is a link or not a plain file, so it cannot be backed up safely",
                        e.path().display()
                    ));
                }
                found.insert(e.path());
                if found.len() > MAX_FILES {
                    return Err(format!(
                        "this game has more than {MAX_FILES} save and state files, more than EmuWiz backs up before cheats"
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
            pre_cheat::Protection::Reused(snapshot) => {
                done.reused += 1;
                done.snapshot_ids.push(snapshot.manifest.snapshot_id);
            }
            pre_cheat::Protection::Made(snapshot) => {
                done.made += 1;
                done.snapshot_ids.push(snapshot.manifest.snapshot_id);
            }
        }
    }
    Ok(done)
}

#[cfg(test)]
#[path = "play_protect/tests.rs"]
mod tests;
