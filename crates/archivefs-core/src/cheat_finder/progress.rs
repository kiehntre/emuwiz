//! Where a Cheat Finder session starts (owner, 2026-12-02): from the
//! player's existing save, from a compatible save state, or from a new
//! game. The finder copies the chosen files into its own scratch profile
//! ([`FinderProgress`], seeded by the session); the player's files are only
//! read.
//!
//! No save engine of its own: the files are the ones RetroArch keeps for
//! this game and core ([`play_protect::save_files`], the same list the
//! pre-cheat backup uses), and each is offered only when CHRONOS's Saves
//! inventory accepts it as this emulator's save or state
//! ([`crate::save_library::pre_cheat::location_for_path`]: remembered
//! folders, local storage only). A state is RetroArch's own for this core,
//! so it is compatible by where it is kept; RetroArch checks the state
//! itself when it loads it, and a state it rejects leaves the game at its
//! start, which the session shows.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::play_protect;
use super::retroarch_stdin::session::FinderProgress;
use crate::save_snapshots::{SaveArtifactType, SaveLocation};

/// One way to start, with what the page shows for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartChoice {
    pub progress: FinderProgress,
    /// The file (the `.srm` for a save) the person recognises.
    pub shown: PathBuf,
    /// Last written, seconds since 1970, when known.
    pub modified_unix: Option<i64>,
    /// For a state: how sure EmuWiz is that this RetroArch and core made
    /// it. `None` for a save.
    pub trust: Option<StateTrust>,
}

/// CHRONOS's three levels for a RetroArch state (owner 2026-12-02). A
/// finder copy can never harm progress, so Verified is offered plainly,
/// Unknown with its warning, and Incompatible not at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateTrust {
    Verified,
    Unknown(String),
    Incompatible(String),
}

/// Until CHRONOS's state-origin records (PR 2b) can be asked, every state
/// is Unknown, in CHRONOS's words.
pub const UNKNOWN_STATE: &str = "EmuWiz can't confirm this state was made by this RetroArch and \
     core; it may fail to load.";

/// The production trust for a state today ([`UNKNOWN_STATE`]).
pub fn state_trust_until_records(_state: &Path) -> StateTrust {
    StateTrust::Unknown(UNKNOWN_STATE.into())
}

/// The starts offered for one game, newest first within each kind.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartChoices {
    pub saves: Vec<StartChoice>,
    pub states: Vec<StartChoice>,
    /// Files found but not offered, each with why, in plain words.
    pub not_offered: Vec<String>,
}

fn modified(path: &Path) -> Option<i64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
}

/// What follows the game's own name: `.srm`, `.state2`... (save_files only
/// lists names that start with it, so a dot in the name is never split).
fn ext(path: &Path, stem: &str) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(stem))
        .and_then(|rest| rest.strip_prefix('.'))
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// The starts for `content` from the player's RetroArch save and state
/// folders. `locate` is CHRONOS's gate (production:
/// `pre_cheat::location_for_path(StateEmulator::RetroArch, ..)`); a file it
/// refuses is listed under `not_offered`. A save is its `.srm` with the
/// `.rtc` kept beside it; `.sav`/`.ldci` files are other emulators' and are
/// not offered.
pub fn start_choices(
    folders: &play_protect::SaveFolders,
    core_library_name: &str,
    content: &Path,
    locate: &dyn Fn(&Path, SaveArtifactType) -> Result<SaveLocation, String>,
    state_trust: &dyn Fn(&Path) -> StateTrust,
) -> StartChoices {
    let mut out = StartChoices::default();
    let files = match play_protect::save_files(folders, core_library_name, content) {
        Ok(files) => files,
        Err(why) => {
            out.not_offered.push(why);
            return out;
        }
    };
    let stem = content
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    // A save RetroArch keeps beside the game is accepted the same narrow way
    // Play with cheats accepts it (Codex P2, #626).
    let beside: Vec<PathBuf> = folders.beside_game.iter().cloned().collect();
    let accepted =
        |file: &Path, kind: SaveArtifactType, out: &mut StartChoices| match or_beside_game(
            locate(file, kind),
            file,
            kind,
            &beside,
        ) {
            Ok(_) => true,
            Err(why) => {
                out.not_offered.push(format!("{}: {why}", file.display()));
                false
            }
        };
    for file in &files {
        let e = ext(file, stem);
        if e.starts_with("state") {
            if !accepted(file, SaveArtifactType::SaveState, &mut out) {
                continue;
            }
            let trust = state_trust(file);
            if let StateTrust::Incompatible(why) = &trust {
                out.not_offered.push(format!("{}: {why}", file.display()));
                continue;
            }
            out.states.push(StartChoice {
                progress: FinderProgress::State(file.clone()),
                shown: file.clone(),
                modified_unix: modified(file),
                trust: Some(trust),
            });
        } else if e == "srm" {
            if !accepted(file, SaveArtifactType::Sram, &mut out) {
                continue;
            }
            let mut set = vec![file.clone()];
            let rtc = file.with_extension("rtc");
            if files.contains(&rtc) && accepted(&rtc, SaveArtifactType::Sram, &mut out) {
                set.push(rtc);
            }
            out.saves.push(StartChoice {
                progress: FinderProgress::Save(set),
                shown: file.clone(),
                modified_unix: modified(file),
                trust: None,
            });
        }
    }
    let newest_first = |a: &StartChoice, b: &StartChoice| {
        b.modified_unix
            .cmp(&a.modified_unix)
            .then(a.shown.cmp(&b.shown))
    };
    out.saves.sort_by(newest_first);
    out.states.sort_by(newest_first);
    out
}

/// The player's save folders for `content`, exactly as Play with cheats
/// backs them up (CHRONOS's [`play_protect::effective_save_folders`]).
pub fn player_save_folders(
    real_config: &Path,
    overrides: &[PathBuf],
    save_dir: &Path,
    state_dir: &Path,
    content: &Path,
) -> Result<play_protect::SaveFolders, String> {
    play_protect::effective_save_folders(real_config, overrides, save_dir, state_dir, content)
}

/// What the person chose, as the session takes it (`None`: a new game).
pub fn chosen(choices: &StartChoices, pick: &StartPick) -> Option<FinderProgress> {
    match pick {
        StartPick::NewGame => None,
        StartPick::Save(i) => choices.saves.get(*i).map(|c| c.progress.clone()),
        StartPick::State(i) => choices.states.get(*i).map(|c| c.progress.clone()),
    }
}

/// The three starts the page offers (owner 2026-12-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartPick {
    /// Continue from my existing save (index into `saves`).
    Save(usize),
    /// Load a compatible save state (index into `states`).
    State(usize),
    #[default]
    NewGame,
}

/// CHRONOS's gate `located`, with one narrow addition: a file in the game's
/// own folder, when RetroArch's settings keep saves there (`beside_game`),
/// is named by its own place although no inventoried save folder lists it.
/// Only that refusal ([`crate::save_library::pre_cheat::NOT_LISTED`]) is relaxed; the storage
/// guard and every other refusal still stand.
pub fn or_beside_game(
    located: Result<SaveLocation, String>,
    path: &Path,
    kind: SaveArtifactType,
    beside_game: &[PathBuf],
) -> Result<SaveLocation, String> {
    located.or_else(|why| {
        if why.ends_with(crate::save_library::pre_cheat::NOT_LISTED)
            && path
                .parent()
                .is_some_and(|p| beside_game.iter().any(|b| b == p))
        {
            Ok(SaveLocation {
                path: path.to_path_buf(),
                emulator: Some("RetroArch".into()),
                profile: None,
                artifact_type: kind,
                provenance: crate::save_snapshots::SaveProvenance::ConfiguredPath,
            })
        } else {
            Err(why)
        }
    })
}

/// The production gate: CHRONOS's Saves inventory for RetroArch, after its
/// storage guard (local, whole storage only; nothing remote is read).
pub fn chronos_gate(path: &Path, kind: SaveArtifactType) -> Result<SaveLocation, String> {
    // The whole-storage check stays first: `or_beside_game` relies on it
    // having passed before it relaxes the "not listed" refusal.
    let guard = crate::save_library::storage::Guard::default();
    guard.require_whole(path)?;
    crate::save_library::pre_cheat::location_for_path(
        crate::persistent_state_inventory::StateEmulator::RetroArch,
        path,
        kind,
        &guard,
    )
}

#[cfg(test)]
mod tests;
