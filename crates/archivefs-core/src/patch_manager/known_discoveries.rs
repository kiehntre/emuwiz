//! A private, read-only list of known game discoveries (cheat codes, debug
//! menus, level selects) that someone has published but nobody here has tested.
//!
//! The list is the user's own file (a ROSETTA-style `index.json`), read in
//! place and never copied into the repository, a build or an emulator. Every
//! entry is *not tested* and *never* switched on or installed from here: it is
//! only shown, searched and copied as text. An entry names its game only by
//! its cheat-file name (title and region), so it is offered for a library game
//! only when the system and the whole normalised game name are the same: a
//! different region, revision or similar title is never matched. Entries
//! tested and verified against an exact game file go through the normal
//! cheat-file import instead (see `user_cheat_import`).
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::Deserialize;

/// The most bytes read from a discoveries file.
pub const KNOWN_DISCOVERIES_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// The most entries kept from one file.
pub const KNOWN_DISCOVERIES_MAX_ENTRIES: usize = 200_000;

/// What the entry is, in words for a player.
pub const NOT_TESTED_LABEL: &str = "Known, not tested";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KnownDiscoveryNative {
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KnownDiscovery {
    #[serde(default)]
    pub id: String,
    pub system: String,
    pub game: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub native: Option<KnownDiscoveryNative>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub identity_note: String,
    #[serde(default)]
    pub limitations: String,
}

impl KnownDiscovery {
    /// Always true here: only entries marked untested are kept.
    pub fn is_not_tested(&self) -> bool {
        self.status == "published_untested"
    }

    /// The code text, when there is one (some entries are notes only).
    pub fn code(&self) -> Option<&str> {
        self.native
            .as_ref()
            .map(|native| native.code.as_str())
            .filter(|code| !code.is_empty())
    }
}

#[derive(Debug, Deserialize)]
struct DiscoveriesFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownDiscoveries {
    entries: Vec<KnownDiscovery>,
    /// Entries in the file that were not understood or not marked untested.
    pub skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownDiscoveriesError {
    Unreadable(String),
    TooLarge,
    NotADiscoveriesFile(String),
    UnsupportedVersion(u32),
}

impl std::fmt::Display for KnownDiscoveriesError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(why) => write!(formatter, "the file could not be read: {why}"),
            Self::TooLarge => write!(formatter, "the file is too large to be a discoveries list"),
            Self::NotADiscoveriesFile(why) => {
                write!(formatter, "this is not a discoveries list: {why}")
            }
            Self::UnsupportedVersion(version) => {
                write!(
                    formatter,
                    "discoveries list version {version} is not supported"
                )
            }
        }
    }
}

impl std::error::Error for KnownDiscoveriesError {}

/// Reads the file at `path` in place. Never writes, never follows a link out
/// of a plain file, and keeps only entries marked untested: an entry marked
/// tested belongs to the cheat-file import, not to this list.
pub fn load_known_discoveries(path: &Path) -> Result<KnownDiscoveries, KnownDiscoveriesError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| KnownDiscoveriesError::Unreadable(error.to_string()))?;
    if !metadata.is_file() {
        return Err(KnownDiscoveriesError::Unreadable(
            "not a plain file".to_string(),
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|error| KnownDiscoveriesError::Unreadable(error.to_string()))?
        .take(KNOWN_DISCOVERIES_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| KnownDiscoveriesError::Unreadable(error.to_string()))?;
    if bytes.len() as u64 > KNOWN_DISCOVERIES_MAX_BYTES {
        return Err(KnownDiscoveriesError::TooLarge);
    }
    parse_known_discoveries(&bytes)
}

pub fn parse_known_discoveries(bytes: &[u8]) -> Result<KnownDiscoveries, KnownDiscoveriesError> {
    let file: DiscoveriesFile = serde_json::from_slice(bytes)
        .map_err(|error| KnownDiscoveriesError::NotADiscoveriesFile(error.to_string()))?;
    if file.version != 1 {
        return Err(KnownDiscoveriesError::UnsupportedVersion(file.version));
    }
    let mut kept = Vec::new();
    let mut skipped = 0usize;
    for value in file.entries {
        match serde_json::from_value::<KnownDiscovery>(value) {
            Ok(entry) if entry.is_not_tested() && kept.len() < KNOWN_DISCOVERIES_MAX_ENTRIES => {
                kept.push(entry)
            }
            _ => skipped += 1,
        }
    }
    Ok(KnownDiscoveries {
        entries: kept,
        skipped,
    })
}

fn normalise(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl KnownDiscoveries {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Entries whose game, title, system or category contains every word of
    /// `query` (any order, any case). An empty query lists the first `limit`.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&KnownDiscovery> {
        let words: Vec<String> = query.split_whitespace().map(normalise).collect();
        self.entries
            .iter()
            .filter(|entry| {
                let hay = normalise(&format!(
                    "{} {} {} {}",
                    entry.game, entry.title, entry.system, entry.category
                ));
                words
                    .iter()
                    .all(|word| word.is_empty() || hay.contains(word))
            })
            .take(limit)
            .collect()
    }

    /// Entries for one library game: the same system and the same whole game
    /// name once case, spacing and punctuation are ignored. The region and
    /// revision are part of the name, so another region never matches.
    pub fn for_game(&self, platform: &str, title: &str) -> Vec<&KnownDiscovery> {
        let Some(platform) = crate::canonical_platform_for_alias(platform) else {
            return Vec::new();
        };
        let wanted = normalise(title);
        if wanted.is_empty() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|entry| {
                normalise(&entry.game) == wanted
                    && crate::canonical_platform_for_alias(&entry.system) == Some(platform)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"{"version":1,"entries":[
      {"id":"a","system":"Sega - Mega Drive - Genesis","game":"Ristar (USA, Europe)","category":"level_select","title":"Round select","native":{"format":"retroarch_cht","code":"ATBT-AA5G+A4GA-L5EW"},"status":"published_untested"},
      {"id":"b","system":"Sega - Mega Drive - Genesis","game":"Ristar (Japan)","category":"debug_menu","title":"Debug","native":{"format":"retroarch_cht","code":""},"status":"published_untested"},
      {"id":"c","system":"Sega - Mega Drive - Genesis","game":"Sonic The Hedgehog 2 (World)","title":"x","status":"emulator_tested"},
      {"id":"d","game":"no system","status":"published_untested"}
    ]}"#;

    fn list() -> KnownDiscoveries {
        parse_known_discoveries(FILE.as_bytes()).unwrap()
    }

    #[test]
    fn only_untested_entries_are_kept_and_the_rest_are_counted_not_hidden() {
        let list = list();
        assert_eq!(list.len(), 2);
        assert_eq!(list.skipped, 2);
        assert!(
            list.search("", 10)
                .iter()
                .all(|entry| entry.is_not_tested())
        );
    }

    #[test]
    fn a_game_gets_entries_only_for_its_exact_name_and_system() {
        let list = list();
        let found = list.for_game("Mega Drive", "ristar (usa, europe)");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "a");
        // Another region, a prefix, another system, or no system: nothing.
        assert!(list.for_game("Mega Drive", "Ristar").is_empty());
        assert!(list.for_game("Mega Drive", "Ristar (Europe)").is_empty());
        assert!(list.for_game("SNES", "Ristar (USA, Europe)").is_empty());
        assert!(
            list.for_game("not a system", "Ristar (USA, Europe)")
                .is_empty()
        );
    }

    #[test]
    fn search_needs_every_word_in_any_order_and_notes_have_no_code() {
        let list = list();
        assert_eq!(list.search("round ristar", 10).len(), 1);
        assert!(list.search("round zelda", 10).is_empty());
        let note = list.search("debug", 10);
        assert_eq!(note.len(), 1);
        assert_eq!(note[0].code(), None);
    }

    #[test]
    fn a_wrong_version_or_a_non_list_is_refused_clearly() {
        assert_eq!(
            parse_known_discoveries(br#"{"version":2,"entries":[]}"#),
            Err(KnownDiscoveriesError::UnsupportedVersion(2))
        );
        assert!(matches!(
            parse_known_discoveries(b"not json"),
            Err(KnownDiscoveriesError::NotADiscoveriesFile(_))
        ));
    }

    #[test]
    fn loading_is_read_only_and_refuses_a_link_or_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.json");
        std::fs::write(&file, FILE).unwrap();
        let before = std::fs::read(&file).unwrap();
        assert_eq!(load_known_discoveries(&file).unwrap().len(), 2);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(load_known_discoveries(&link).is_err());
        assert!(load_known_discoveries(dir.path()).is_err());
    }
}
