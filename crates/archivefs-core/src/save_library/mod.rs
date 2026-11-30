//! Save library: the saves and save states on this machine, by game.
//!
//! A thin layer over what EmuWiz already has. Memory cards are found and read
//! by [`crate::memory_card_manager`]; this module adds DuckStation and PCSX2
//! save states ([`states`]), every install of those two emulators (including
//! portable ones, and more than one at a time), the tie between a save and a
//! library game ([`associate`]) and verified backups and exports
//! ([`preserve`]).
//!
//! Rules that hold everywhere here:
//!
//! 1. **An original is only ever read.** Nothing here can write to, move,
//!    replace or delete a card, a save or a state. Every result is a new file
//!    outside the emulators' own folders.
//! 2. **A tie to a game is only as strong as its evidence**, and says which
//!    evidence that is. A name is a suggestion, never a confirmation.
//!
//! Other emulators: a source only has to yield [`SaveEntry`] values. Nothing
//! after [`load`] knows which emulator wrote them.

use crate::memory_card_manager::{
    self as cards, CardFormat, CardHealth, CardPlatform,
    discovery::{self, FoundCard},
};
use crate::patch_manager::duckstation_native::ini_value;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub mod associate;
pub mod catalogue;
pub mod preserve;
pub mod states;
pub mod storage;
#[cfg(test)]
mod tests;

const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
const MAX_GAME_INDEX_BYTES: u64 = 32 * 1024 * 1024;
/// Entries looked at in one state folder.
const MAX_STATES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum StateEmulator {
    DuckStation,
    Pcsx2,
}

impl StateEmulator {
    pub fn label(self) -> &'static str {
        match self {
            Self::DuckStation => "DuckStation",
            Self::Pcsx2 => "PCSX2",
        }
    }
}

/// One install's data folder.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EmulatorProfile {
    pub emulator: StateEmulator,
    pub root: PathBuf,
}

/// Where to look.
#[derive(Debug, Clone, Default)]
pub struct SearchRoots {
    /// Install data folders, each with its own settings file.
    pub profiles: Vec<EmulatorProfile>,
    /// Stand-ins for home, config and data, for the standard card folders
    /// (RetroArch and RPCS3 included).
    pub standard: Option<(PathBuf, PathBuf, PathBuf)>,
    /// Also ask EmuWiz's own emulator configuration for card folders.
    pub configured: bool,
    /// Copies of PCSX2's `GameIndex.yaml`, which names games by disc code.
    pub game_indexes: Vec<PathBuf>,
    /// RetroArch settings folders, for what its playlists and database say.
    pub retroarch_configs: Vec<PathBuf>,
}

impl SearchRoots {
    /// This user's emulators. Looks only at known install locations.
    pub fn live() -> Self {
        let mut profiles = BTreeSet::new();
        let found = crate::diagnostics::profiles::DiscoveredProfiles::from_environment(Vec::new());
        if let Ok(discovery) = &found.duckstation {
            for profile in &discovery.profiles {
                profiles.insert((
                    StateEmulator::DuckStation,
                    profile.configuration_path.clone(),
                ));
                for executable in &profile.executable_candidates {
                    if let Some(folder) = portable_folder(&executable.path, "portable.txt") {
                        profiles.insert((StateEmulator::DuckStation, folder));
                    }
                }
            }
        }
        if let Ok(discovery) = &found.pcsx2 {
            for profile in &discovery.profiles {
                profiles.insert((StateEmulator::Pcsx2, profile.configuration_path.clone()));
                for executable in &profile.executable_candidates {
                    for marker in ["portable.ini", "portable.txt"] {
                        if let Some(folder) = portable_folder(&executable.path, marker) {
                            profiles.insert((StateEmulator::Pcsx2, folder));
                        }
                    }
                }
            }
        }
        // Installs the person has already pointed EmuWiz at.
        for remembered in
            crate::patch_manager::load_remembered_emulator_profiles_default().unwrap_or_default()
        {
            match remembered.adapter.as_str() {
                "duckstation" => profiles.insert((StateEmulator::DuckStation, remembered.root)),
                "pcsx2" => profiles.insert((StateEmulator::Pcsx2, remembered.root)),
                _ => false,
            };
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute());
        let standard = home.map(|home| {
            let or = |name: &str, fallback: &str| {
                std::env::var_os(name)
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .unwrap_or_else(|| home.join(fallback))
            };
            let config = or("XDG_CONFIG_HOME", ".config");
            let data = or("XDG_DATA_HOME", ".local/share");
            (home, config, data)
        });
        let mut game_indexes = vec![
            PathBuf::from("/usr/share/PCSX2/resources/GameIndex.yaml"),
            PathBuf::from(
                "/var/lib/flatpak/app/net.pcsx2.PCSX2/current/active/files/bin/resources/GameIndex.yaml",
            ),
        ];
        if let Some((_, _, data)) = &standard {
            game_indexes.push(data.join(
                "flatpak/app/net.pcsx2.PCSX2/current/active/files/bin/resources/GameIndex.yaml",
            ));
        }
        let retroarch_configs = standard
            .iter()
            .flat_map(|(home, config, _)| {
                [
                    config.join("retroarch"),
                    home.join(".var/app/org.libretro.RetroArch/config/retroarch"),
                ]
            })
            .collect();
        Self {
            retroarch_configs,
            profiles: profiles
                .into_iter()
                .map(|(emulator, root)| EmulatorProfile { emulator, root })
                .collect(),
            standard,
            configured: true,
            game_indexes,
        }
    }
}

/// The folder an executable keeps its data in when `marker` sits beside it
/// (a portable install). Follows the link a launcher name usually is.
fn portable_folder(executable: &Path, marker: &str) -> Option<PathBuf> {
    let real = fs::canonicalize(executable).ok()?;
    let folder = real.parent()?;
    fs::metadata(folder.join(marker))
        .is_ok_and(|meta| meta.is_file())
        .then(|| folder.to_path_buf())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum EntryKind {
    /// One save on a memory card.
    CardSave {
        /// The name the card stores: what selects it for export.
        name: String,
        card_format: CardFormat,
        /// `mcs` / `psu`, when this save can be exported on its own.
        export_format: Option<&'static str>,
    },
    State {
        slot: states::Slot,
        /// The emulator's own format version, when the file states it.
        version: Option<u32>,
        /// The game file the emulator recorded, when it records one.
        game_file: Option<PathBuf>,
    },
}

/// One save or save state. `source` is only ever read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SaveEntry {
    pub kind: EntryKind,
    pub platform: CardPlatform,
    pub emulator: String,
    /// The card (file or folder) or the state file.
    pub source: PathBuf,
    /// The title written by the game or the emulator.
    pub title: Option<String>,
    /// For example `SLUS-20915`.
    pub product_code: Option<String>,
    /// Where the product code was read, in plain words.
    pub code_evidence: &'static str,
    pub size_bytes: u64,
    /// Modification time of the file on disk.
    pub modified_unix: Option<i64>,
    /// The time the console wrote inside the save, as stored.
    pub internal_modified: Option<String>,
    pub notes: Vec<String>,
}

impl SaveEntry {
    pub fn is_state(&self) -> bool {
        matches!(self.kind, EntryKind::State { .. })
    }
}

/// One card, whatever is on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CardSummary {
    pub path: PathBuf,
    pub emulator: String,
    pub format: CardFormat,
    pub health: CardHealth,
    pub saves: usize,
    pub size_bytes: u64,
    pub free_space: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SaveLibrary {
    pub entries: Vec<SaveEntry>,
    pub cards: Vec<CardSummary>,
    /// Folders saves were looked for in: nothing is ever written to these.
    pub save_folders: Vec<PathBuf>,
    /// Disc code to game name, from PCSX2's own index. Only codes seen here.
    pub index_names: BTreeMap<String, String>,
    /// What RetroArch knows about the disc codes seen here. Suggestions only.
    #[serde(skip)]
    pub catalogue: catalogue::Catalogue,
    /// What could not be read, in plain words.
    pub problems: Vec<String>,
}

/// Letters and digits only, upper case: `SLUS_203.12` and `SLUS-20312` agree.
pub fn plain_code(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_uppercase())
        .collect()
}

/// Finds and reads every save and state under `roots`. Read-only.
pub fn load(roots: &SearchRoots) -> SaveLibrary {
    let mut library = SaveLibrary::default();
    let mut found: Vec<FoundCard> = Vec::new();
    let mut state_folders: BTreeSet<(StateEmulator, PathBuf)> = BTreeSet::new();

    for profile in &roots.profiles {
        if !fs::metadata(&profile.root).is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        match profile_folders(profile) {
            Ok((card_folder, state_folder)) => {
                found.extend(discovery::find_cards_in(
                    &card_folder,
                    Some(profile.emulator.label()),
                ));
                library.save_folders.push(card_folder);
                library.save_folders.push(state_folder.clone());
                state_folders.insert((profile.emulator, state_folder));
            }
            Err(why) => library.problems.push(format!(
                "{} in {}: {why}",
                profile.emulator.label(),
                profile.root.display()
            )),
        }
    }
    if let Some((home, config, data)) = &roots.standard
        && !roots.configured
    {
        found.extend(discovery::find_cards_in_standard_folders(
            home, config, data,
        ));
    }
    if roots.configured {
        let search = discovery::find_configured_cards();
        found.extend(search.cards);
        library.problems.extend(search.unavailable);
    }
    let home = roots.standard.as_ref().map(|(home, _, _)| home.as_path());
    for folder in catalogue::save_folders(&roots.retroarch_configs, home) {
        found.extend(discovery::find_cards_in(&folder, Some("RetroArch")));
        // Saves sorted into a folder per core, as in the usual place.
        for sub_folder in fs::read_dir(&folder)
            .into_iter()
            .flatten()
            .flatten()
            .take(512)
        {
            if sub_folder.file_type().is_ok_and(|kind| kind.is_dir()) {
                found.extend(discovery::find_cards_in(
                    &sub_folder.path(),
                    Some("RetroArch"),
                ));
            }
        }
        library.save_folders.push(folder);
    }
    for card in discovery::without_duplicates(found) {
        if let Some(folder) = card.path.parent() {
            library.save_folders.push(folder.to_path_buf());
        }
        read_card(&card, &mut library);
    }
    let mut seen = BTreeSet::new();
    for (emulator, folder) in state_folders {
        read_states(emulator, &folder, &mut seen, &mut library);
    }
    library.save_folders.sort();
    library.save_folders.dedup();
    library.problems.sort();
    library.problems.dedup();
    let wanted: BTreeSet<String> = library
        .entries
        .iter()
        .filter(|entry| entry.platform == CardPlatform::PlayStation2)
        .filter_map(|entry| entry.product_code.clone())
        .collect();
    library.index_names = game_names(&roots.game_indexes, &wanted);
    let codes = library
        .entries
        .iter()
        .filter_map(|entry| {
            let code = plain_code(entry.product_code.as_deref()?);
            Some((entry.platform.label(), code))
        })
        .collect();
    library.catalogue = catalogue::look_up(&roots.retroarch_configs, home, &codes);
    library
}

/// The card folder and the state folder an install uses, from its settings.
fn profile_folders(profile: &EmulatorProfile) -> Result<(PathBuf, PathBuf), String> {
    match profile.emulator {
        StateEmulator::DuckStation => {
            let (cards, _) =
                crate::patch_manager::resolve_duckstation_memory_cards_folder(&profile.root)
                    .map_err(|refusal| {
                        format!("the memory-card folder was refused: {refusal:?}")
                    })?;
            let text = settings_text(&profile.root.join("settings.ini"))?;
            let states = setting(&text, "SaveStates")?;
            Ok((
                cards,
                profile.root.join(states.as_deref().unwrap_or("savestates")),
            ))
        }
        StateEmulator::Pcsx2 => {
            let text = settings_text(&profile.root.join("inis/PCSX2.ini"))?;
            let cards = setting(&text, "MemoryCards")?;
            let states = setting(&text, "Savestates")?;
            Ok((
                profile.root.join(cards.as_deref().unwrap_or("memcards")),
                profile.root.join(states.as_deref().unwrap_or("sstates")),
            ))
        }
    }
}

fn setting(text: &str, key: &str) -> Result<Option<String>, String> {
    Ok(ini_value(text, "Folders", key)?
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty()))
}

fn settings_text(path: &Path) -> Result<String, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_SETTINGS_BYTES => {
            fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
        }
        Ok(_) => Err(format!("{} is not a plain settings file", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn read_card(card: &FoundCard, library: &mut SaveLibrary) {
    let report = match cards::read_card(&card.path) {
        Ok(report) => report,
        Err(error) => {
            library
                .problems
                .push(format!("{}: {error}", card.path.display()));
            return;
        }
    };
    let Some(platform) = report.format.platform() else {
        return;
    };
    let emulator = card
        .emulator
        .clone()
        .unwrap_or_else(|| "Unknown".to_string());
    let modified_unix = fs::symlink_metadata(&card.path)
        .ok()
        .map(|meta| meta.mtime());
    for save in &report.saves {
        library.entries.push(SaveEntry {
            kind: EntryKind::CardSave {
                name: save.name.clone(),
                card_format: report.format,
                export_format: report.export_format,
            },
            platform,
            emulator: emulator.clone(),
            source: card.path.clone(),
            title: save.title.clone(),
            product_code: save.product_code.clone(),
            code_evidence: "written by the game in the save's name on the card",
            size_bytes: save.size_bytes,
            modified_unix,
            internal_modified: save.modified.clone(),
            notes: save.notes.clone(),
        });
    }
    library.cards.push(CardSummary {
        path: card.path.clone(),
        emulator,
        format: report.format,
        health: report.health,
        saves: report.saves.len(),
        size_bytes: report.size_bytes,
        free_space: report.free_space,
        notes: report.notes,
    });
}

fn read_states(
    emulator: StateEmulator,
    folder: &Path,
    seen: &mut BTreeSet<PathBuf>,
    library: &mut SaveLibrary,
) {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            library
                .problems
                .push(format!("{}: {error}", folder.display()));
            return;
        }
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    if paths.len() > MAX_STATES {
        library.problems.push(format!(
            "{} holds more than {MAX_STATES} items; only the first {MAX_STATES} were looked at",
            folder.display()
        ));
        paths.truncate(MAX_STATES);
    }
    for path in paths {
        if !states::named_like_a_state(emulator, &path) {
            continue;
        }
        if !seen.insert(fs::canonicalize(&path).unwrap_or_else(|_| path.clone())) {
            continue;
        }
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => meta,
            _ => {
                library.problems.push(format!(
                    "{} is not a plain file, so it was not read",
                    path.display()
                ));
                continue;
            }
        };
        match states::read_state(emulator, &path) {
            Ok(info) => library.entries.push(SaveEntry {
                kind: EntryKind::State {
                    slot: info.slot,
                    version: info.version,
                    game_file: info.game_file,
                },
                platform: match emulator {
                    StateEmulator::DuckStation => CardPlatform::PlayStation,
                    StateEmulator::Pcsx2 => CardPlatform::PlayStation2,
                },
                emulator: emulator.label().to_string(),
                source: path,
                title: info.title,
                product_code: info.product_code,
                code_evidence: info.code_evidence,
                size_bytes: meta.len(),
                modified_unix: Some(meta.mtime()),
                internal_modified: None,
                notes: Vec::new(),
            }),
            Err(why) => library.problems.push(format!("{}: {why}", path.display())),
        }
    }
}

/// Names for the wanted disc codes from PCSX2's `GameIndex.yaml`: a top-level
/// `CODE:` line followed by an indented `name: "…"`. Anything else is skipped.
fn game_names(indexes: &[PathBuf], wanted: &BTreeSet<String>) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    if wanted.is_empty() {
        return names;
    }
    for path in indexes {
        let Ok(file) = fs::File::open(path) else {
            continue;
        };
        if !file
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_GAME_INDEX_BYTES)
        {
            continue;
        }
        let mut text = String::new();
        if file
            .take(MAX_GAME_INDEX_BYTES)
            .read_to_string(&mut text)
            .is_err()
        {
            continue;
        }
        let mut current: Option<&str> = None;
        for line in text.lines() {
            if !line.starts_with([' ', '#']) {
                current = line
                    .strip_suffix(':')
                    .filter(|code| wanted.contains(*code) && !names.contains_key(*code));
            } else if let Some(code) = current
                && let Some(name) = line.trim().strip_prefix("name:")
            {
                let name = name.trim().trim_matches('"').trim();
                if !name.is_empty() {
                    names.insert(code.to_string(), name.to_string());
                }
                current = None;
            }
        }
        if names.len() == wanted.len() {
            break;
        }
    }
    names
}

/// Everything found for one game (one disc code on one console).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GameSaves {
    pub platform: CardPlatform,
    /// `None`: saves that carry no disc code (console settings, for example).
    pub product_code: Option<String>,
    /// The best name the saves themselves give; the library's is better.
    pub title: String,
    /// Indexes into [`SaveLibrary::entries`], newest first.
    pub entries: Vec<usize>,
}

impl GameSaves {
    /// Stable across refreshes.
    pub fn key(&self) -> String {
        format!(
            "{}:{}",
            self.platform.label(),
            self.product_code
                .as_deref()
                .map(plain_code)
                .unwrap_or_default()
        )
    }
}

/// Groups saves and states by console and disc code, sorted by name.
pub fn by_game(library: &SaveLibrary) -> Vec<GameSaves> {
    let mut groups: BTreeMap<(&'static str, String), Vec<usize>> = BTreeMap::new();
    for (index, entry) in library.entries.iter().enumerate() {
        let code = entry
            .product_code
            .as_deref()
            .map(plain_code)
            .unwrap_or_default();
        groups
            .entry((entry.platform.label(), code))
            .or_default()
            .push(index);
    }
    let mut games: Vec<GameSaves> = groups
        .into_values()
        .map(|mut entries| {
            entries.sort_by_key(|index| {
                let entry = &library.entries[*index];
                (entry.is_state(), std::cmp::Reverse(entry.modified_unix))
            });
            let first = &library.entries[entries[0]];
            let code = first.product_code.clone();
            let named = |state: bool| {
                entries.iter().find_map(|index| {
                    let entry = &library.entries[*index];
                    (entry.is_state() == state)
                        .then(|| entry.title.clone())
                        .flatten()
                })
            };
            let title = match &code {
                None => "Saves without a game code".to_string(),
                Some(code) => library
                    .index_names
                    .get(code)
                    .cloned()
                    .or_else(|| named(true))
                    .or_else(|| named(false))
                    .unwrap_or_else(|| code.clone()),
            };
            GameSaves {
                platform: first.platform,
                product_code: code,
                title,
                entries,
            }
        })
        .collect();
    games.sort_by_key(|game| (game.product_code.is_none(), game.title.to_lowercase()));
    games
}
