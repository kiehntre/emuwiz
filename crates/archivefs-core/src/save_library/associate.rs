//! Which library game a group of saves belongs to, and how that is known.
//!
//! Strongest first: the disc code EmuWiz verified inside the library's game
//! file; a disc check the person asked for; the exact game file the emulator
//! recorded; the person's own choice; a matching name. A name never confirms.

use super::{EntryKind, GameSaves, SaveLibrary, plain_code};
use crate::game_identity::{IdentityKind, IdentityStatus, inspect_game_identity};
use crate::memory_card_manager::CardPlatform;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// What is needed to know about a game in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryGame {
    pub id: i64,
    pub title: String,
    pub path: PathBuf,
    pub platform: CardPlatform,
    /// Disc codes EmuWiz verified inside the game file.
    pub verified_codes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Strength {
    NotInLibrary,
    PossibleByName,
    ChosenByYou,
    RecordedByEmulator,
    DiscChecked,
    DiscVerified,
}

impl Strength {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInLibrary => "Not matched to a library game",
            Self::PossibleByName => "Possible match by name",
            Self::ChosenByYou => "Linked by you",
            Self::RecordedByEmulator => "Emulator recorded this game file",
            Self::DiscChecked => "Disc code checked",
            Self::DiscVerified => "Disc code matches",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::NotInLibrary => {
                "No game in your library has this disc code, and none has this name."
            }
            Self::PossibleByName => {
                "Only the name matches. Check the disc to confirm, or link the game yourself."
            }
            Self::ChosenByYou => "You linked these saves to this game. EmuWiz has not checked it.",
            Self::RecordedByEmulator => {
                "The emulator wrote this exact game file into the save state."
            }
            Self::DiscChecked => {
                "EmuWiz read the disc code inside the game file, and it is the code in the save."
            }
            Self::DiscVerified => {
                "The disc code in the save is the one EmuWiz verified inside the game file."
            }
        }
    }

    /// Anything better than a name.
    pub fn is_link(self) -> bool {
        self > Self::PossibleByName
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Association {
    pub strength: Strength,
    /// Library ids. More than one when the library holds several copies (or,
    /// for a name match, several games of that name).
    pub games: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CheckedDisc {
    size: u64,
    modified_unix: i64,
    inode: u64,
    code: String,
}

/// Links the person made and discs they had checked. EmuWiz's own small file;
/// it holds nothing of the saves themselves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Links {
    format_version: u32,
    /// Group key to game file.
    chosen: BTreeMap<String, PathBuf>,
    checked: BTreeMap<PathBuf, CheckedDisc>,
}

const LINKS_VERSION: u32 = 1;
const MAX_LINKS_BYTES: u64 = 8 * 1024 * 1024;

impl Links {
    /// `<data dir>/save-manager/links.json`.
    pub fn default_path() -> crate::Result<PathBuf> {
        Ok(crate::app_dirs::data_dir()?.join("save-manager/links.json"))
    }

    /// Missing is empty. Unreadable is an error, so it is never overwritten.
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Ok(meta) if meta.is_file() && meta.len() <= MAX_LINKS_BYTES => {}
            _ => return Err(format!("{} cannot be read", path.display())),
        }
        let bytes = fs::read(path).map_err(|error| error.to_string())?;
        let links: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{} is damaged: {error}", path.display()))?;
        if links.format_version != LINKS_VERSION {
            return Err(format!(
                "{} was written by another version of EmuWiz",
                path.display()
            ));
        }
        Ok(links)
    }

    /// Written beside the old file, then renamed over it.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let folder = path.parent().ok_or("no folder for the links file")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)
            .map_err(|error| error.to_string())?;
        let links = Self {
            format_version: LINKS_VERSION,
            ..self.clone()
        };
        let text = serde_json::to_vec_pretty(&links).map_err(|error| error.to_string())?;
        let work = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&work)
            .and_then(|mut file| {
                file.write_all(&text)?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&work, path));
        if let Err(error) = written {
            let _ = fs::remove_file(&work);
            return Err(error.to_string());
        }
        Ok(())
    }

    pub fn choose(&mut self, game: &GameSaves, file: &Path) {
        self.chosen.insert(game.key(), file.to_path_buf());
    }

    pub fn unlink(&mut self, game: &GameSaves) {
        self.chosen.remove(&game.key());
    }

    pub fn chosen(&self, game: &GameSaves) -> Option<&Path> {
        self.chosen.get(&game.key()).map(PathBuf::as_path)
    }

    /// Remembers what [`check_disc`] read, tied to the file as it was.
    pub fn remember(&mut self, check: &DiscCheck) {
        self.checked.insert(
            check.path.clone(),
            CheckedDisc {
                size: check.size,
                modified_unix: check.modified_unix,
                inode: check.inode,
                code: check.code.clone(),
            },
        );
    }

    /// The code read from `path`, if the file is still the one checked.
    fn checked_code(&self, path: &Path) -> Option<&str> {
        let checked = self.checked.get(path)?;
        let meta = fs::metadata(path).ok()?;
        (meta.len() == checked.size
            && meta.mtime() == checked.modified_unix
            && meta.ino() == checked.inode)
            .then_some(checked.code.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscCheck {
    pub path: PathBuf,
    pub code: String,
    size: u64,
    modified_unix: i64,
    inode: u64,
}

/// Reads the disc code inside one game file, as EmuWiz's identity inspection
/// verifies it. The game file is only read. `Err` says why there is none.
pub fn check_disc(platform: CardPlatform, path: &Path) -> Result<DiscCheck, String> {
    let before = fs::metadata(path).map_err(|error| error.to_string())?;
    let (hint, kind) = match platform {
        CardPlatform::PlayStation => ("PSX", IdentityKind::Ps1Serial),
        CardPlatform::PlayStation2 => ("PS2", IdentityKind::Ps2Serial),
    };
    let report = inspect_game_identity(path, Some(hint));
    let code = report
        .evidence
        .iter()
        .find(|evidence| evidence.kind == kind && evidence.status == IdentityStatus::Verified)
        .and_then(|evidence| evidence.value.clone())
        .ok_or_else(|| {
            format!(
                "EmuWiz could not read a {} disc code in it",
                platform.label()
            )
        })?;
    let after = fs::metadata(path).map_err(|error| error.to_string())?;
    if (before.len(), before.mtime(), before.ino()) != (after.len(), after.mtime(), after.ino()) {
        return Err("the file changed while it was read".into());
    }
    Ok(DiscCheck {
        path: path.to_path_buf(),
        code,
        size: after.len(),
        modified_unix: after.mtime(),
        inode: after.ino(),
    })
}

/// A title reduced to what two spellings of it share: no bracketed tags, no
/// punctuation, no case, no leading or trailing article.
pub fn plain_title(title: &str) -> String {
    let mut depth = 0u32;
    let mut text = String::new();
    for character in title.chars() {
        match character {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => text.push(character),
            _ => {}
        }
    }
    let lower = text.to_lowercase();
    let lower = lower.trim();
    let lower = lower
        .strip_prefix("the ")
        .or_else(|| lower.strip_suffix(", the"))
        .unwrap_or(lower);
    lower
        .replace(", the -", " -")
        .chars()
        .filter(|character| character.is_alphanumeric())
        .collect()
}

/// The names this group goes by: what games and emulators wrote, and the name
/// of a per-game card (`Title (Region)_1.mcd`).
fn names(library: &SaveLibrary, game: &GameSaves) -> Vec<String> {
    let mut names = vec![plain_title(&game.title)];
    for index in &game.entries {
        let entry = &library.entries[*index];
        if let Some(title) = &entry.title {
            names.push(plain_title(title));
        }
        if matches!(entry.kind, EntryKind::CardSave { .. })
            && let Some(stem) = entry.source.file_stem().and_then(|stem| stem.to_str())
        {
            let stem = stem
                .strip_suffix("_1")
                .or_else(|| stem.strip_suffix("_2"))
                .unwrap_or(stem);
            names.push(plain_title(stem));
        }
    }
    // Too short to mean anything ("007" would match a whole series).
    names.retain(|name| name.chars().count() >= 4);
    names.sort();
    names.dedup();
    names
}

/// The library as [`associate`] needs it, prepared once.
pub struct LibraryIndex<'a> {
    games: &'a [LibraryGame],
    by_code: BTreeMap<(&'static str, String), Vec<usize>>,
    by_path: BTreeMap<&'a Path, usize>,
    by_title: BTreeMap<(&'static str, String), Vec<usize>>,
    checked: BTreeMap<(&'static str, String), Vec<usize>>,
}

impl<'a> LibraryIndex<'a> {
    pub fn new(games: &'a [LibraryGame], links: &Links) -> Self {
        let mut index = Self {
            games,
            by_code: BTreeMap::new(),
            by_path: BTreeMap::new(),
            by_title: BTreeMap::new(),
            checked: BTreeMap::new(),
        };
        for (position, game) in games.iter().enumerate() {
            let platform = game.platform.label();
            for code in &game.verified_codes {
                index
                    .by_code
                    .entry((platform, plain_code(code)))
                    .or_default()
                    .push(position);
            }
            if links.checked.contains_key(&game.path)
                && let Some(code) = links.checked_code(&game.path)
            {
                index
                    .checked
                    .entry((platform, plain_code(code)))
                    .or_default()
                    .push(position);
            }
            index.by_path.insert(&game.path, position);
            index
                .by_title
                .entry((platform, plain_title(&game.title)))
                .or_default()
                .push(position);
        }
        index
    }

    fn ids(&self, positions: &[usize]) -> Vec<i64> {
        positions.iter().map(|at| self.games[*at].id).collect()
    }
}

pub fn associate(
    library: &SaveLibrary,
    game: &GameSaves,
    index: &LibraryIndex<'_>,
    links: &Links,
) -> Association {
    let none = Association {
        strength: Strength::NotInLibrary,
        games: Vec::new(),
    };
    let platform = game.platform.label();
    // Saves with no code at all share one group; nothing ties them to a game.
    let Some(code) = game.product_code.as_deref().map(plain_code) else {
        return none;
    };
    let key = (platform, code);
    if let Some(found) = index.by_code.get(&key) {
        return Association {
            strength: Strength::DiscVerified,
            games: index.ids(found),
        };
    }
    if let Some(found) = index.checked.get(&key) {
        return Association {
            strength: Strength::DiscChecked,
            games: index.ids(found),
        };
    }
    // A file the library knows under this console, whose disc code is not
    // already known to be a different one.
    let usable = |path: &Path| {
        index.by_path.get(path).copied().filter(|at| {
            let candidate = &index.games[*at];
            candidate.platform == game.platform
                && candidate.verified_codes.is_empty()
                && links
                    .checked_code(&candidate.path)
                    .is_none_or(|code| plain_code(code) == key.1)
        })
    };
    let mut recorded: Vec<usize> = game
        .entries
        .iter()
        .filter_map(|at| match &library.entries[*at].kind {
            EntryKind::State {
                game_file: Some(file),
                ..
            } => usable(file),
            _ => None,
        })
        .collect();
    recorded.sort_unstable();
    recorded.dedup();
    if !recorded.is_empty() {
        return Association {
            strength: Strength::RecordedByEmulator,
            games: index.ids(&recorded),
        };
    }
    if let Some(at) = links
        .chosen(game)
        .and_then(|path| index.by_path.get(path).copied())
    {
        return Association {
            strength: Strength::ChosenByYou,
            games: index.ids(&[at]),
        };
    }
    let mut named: Vec<usize> = names(library, game)
        .into_iter()
        .filter_map(|name| index.by_title.get(&(platform, name)))
        .flatten()
        .copied()
        // A disc whose own code is known to be another one is not a match.
        .filter(|at| usable(&index.games[*at].path).is_some())
        .collect();
    named.sort_unstable();
    named.dedup();
    if named.is_empty() {
        return none;
    }
    Association {
        strength: Strength::PossibleByName,
        games: index.ids(&named),
    }
}
