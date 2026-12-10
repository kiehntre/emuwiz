//! A private, read-only list of known game discoveries: cheat codes, debug
//! menus, level selects, passwords, controller sequences, notes and leads.
//!
//! The list is the user's own file (`index.json`, version 1 = a published
//! list, version 2 = the fuller list made by `scripts/known_discoveries_from_
//! rosetta.py`), read in place and never copied into the repository, a build
//! or an emulator. Every entry has a [`Tier`] that says how far it is
//! established, and *nothing* is ever switched on or installed from here: it
//! is only shown, searched and copied as text. An entry is offered for a
//! library game only when the system and the whole normalised game name are
//! the same, so a different region, revision or similar title is never
//! matched; the revision it was made for is always shown with it. Executable
//! cheats are installed only through the cheat-file import, which requires the
//! exact game file (see `user_cheat_import` and `local_cheat_install`).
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
    /// Version 2: verified / research_note / lead / known_untested.
    #[serde(default)]
    pub tier: String,
    /// code, instruction, button_sequence, memory, patch, note.
    #[serde(default)]
    pub kind: String,
    /// Readable steps, password or note text.
    #[serde(default)]
    pub text: String,
    /// The revision the entry was made for, in words.
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub sha1: String,
    #[serde(default)]
    pub sha256: String,
    /// Who tested it and how, when stated.
    #[serde(default)]
    pub tested: String,
    /// The full file name this revision has, when it differs from `game`.
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub identity_note: String,
    #[serde(default)]
    pub limitations: String,
}

/// How an entry's revision relates to the user's game file. Only `Exact`
/// confirms compatibility; nothing else is ever applied or offered as
/// compatible, but all of it can be shown, labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    /// The entry's complete SHA-1 is the file's complete SHA-1.
    Exact,
    /// The entry carries only a partial hash and it is the start of the
    /// file's SHA-1: a possible match, unverified.
    Partial,
    /// The entry names no hash, or the file's hash is not known: the same
    /// title, compatibility not established.
    Unchecked,
    /// The hashes differ: another revision of the game, incompatible.
    Other,
}

/// How far an entry is established, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Verified,
    ResearchNote,
    Lead,
    KnownUntested,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Verified => "Verified",
            Self::ResearchNote => "Research finding",
            Self::Lead => "Unresolved lead",
            Self::KnownUntested => NOT_TESTED_LABEL,
        }
    }
}

impl KnownDiscovery {
    /// Version 1 entries carry only a status; those marked untested are the
    /// "known, not tested" tier.
    pub fn tier(&self) -> Option<Tier> {
        match (self.tier.as_str(), self.status.as_str()) {
            ("verified", _) => Some(Tier::Verified),
            ("research_note", _) => Some(Tier::ResearchNote),
            ("lead", _) => Some(Tier::Lead),
            ("known_untested", _) | ("", "published_untested") => Some(Tier::KnownUntested),
            _ => None,
        }
    }

    /// Compares the entry's revision hash with the file's SHA-1, case ignored.
    /// A partial hash (8 or more hex digits) is never `Exact`: it can only be
    /// `Partial` (a possible match) or `Other` (it is not the file's prefix).
    pub fn fit(&self, file_sha1: Option<&str>) -> Fit {
        fn hex(hash: &str, min: usize) -> Option<String> {
            let hash = hash.trim().to_ascii_lowercase();
            (hash.len() >= min && hash.len() <= 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                .then_some(hash)
        }
        match (hex(&self.sha1, 8), file_sha1.and_then(|f| hex(f, 40))) {
            (Some(entry), Some(file)) if entry.len() == 40 => {
                if entry == file {
                    Fit::Exact
                } else {
                    Fit::Other
                }
            }
            (Some(entry), Some(file)) => {
                if file.starts_with(&entry) {
                    Fit::Partial
                } else {
                    Fit::Other
                }
            }
            _ => Fit::Unchecked,
        }
    }

    /// Whether this entry names `title` (its game or its full file name).
    fn names(&self, wanted: &str) -> bool {
        normalise(&self.game) == wanted
            || (!self.file_name.is_empty() && normalise(&self.file_name) == wanted)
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
    /// Entries in the file that were not understood.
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
/// of a plain file, and keeps every entry with a tier it understands.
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
    if !(1..=2).contains(&file.version) {
        return Err(KnownDiscoveriesError::UnsupportedVersion(file.version));
    }
    let mut kept = Vec::new();
    let mut skipped = 0usize;
    for value in file.entries {
        match serde_json::from_value::<KnownDiscovery>(value) {
            Ok(entry) if entry.tier().is_some() && kept.len() < KNOWN_DISCOVERIES_MAX_ENTRIES => {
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
        let mut found: Vec<&KnownDiscovery> = self
            .entries
            .iter()
            .filter(|entry| {
                let hay = normalise(&format!(
                    "{} {} {} {} {} {} {}",
                    entry.game,
                    entry.title,
                    entry.system,
                    entry.category,
                    entry.text,
                    entry.revision,
                    entry.sha1
                ));
                words
                    .iter()
                    .all(|word| word.is_empty() || hay.contains(word))
            })
            .collect();
        found.sort_by_key(|entry| entry.tier());
        found.truncate(limit);
        found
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
        let mut found: Vec<&KnownDiscovery> = self
            .entries
            .iter()
            .filter(|entry| {
                entry.names(&wanted)
                    && crate::canonical_platform_for_alias(&entry.system) == Some(platform)
            })
            .collect();
        found.sort_by_key(|entry| entry.tier());
        found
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

    const V2: &str = r#"{"version":2,"entries":[
      {"id":"v","system":"Sega - Mega Drive - Genesis","game":"Addams Family, The (USA) (Beta)","tier":"verified","kind":"button_sequence","title":"Room warp","text":"Pause, then A+B.","revision":"USA beta","sha1":"34deb427aaaa","tested":"emulator"},
      {"id":"n","system":"Sega - Mega Drive - Genesis","game":"The Addams Family","file_name":"Addams Family, The (USA) (Beta)","tier":"research_note","kind":"note","title":"Summary","text":"Test string found."},
      {"id":"l","system":"Sega - Mega Drive - Genesis","game":"Addams Family, The (USA) (Beta)","tier":"lead","kind":"note","title":"Open","text":"Hint parser."},
      {"id":"u","system":"Sega - Mega Drive - Genesis","game":"Addams Family, The (USA) (Beta)","tier":"known_untested","kind":"code","title":"Published","native":{"format":"retroarch_cht","code":"1234"}},
      {"id":"x","system":"Sega - Mega Drive - Genesis","game":"G","tier":"made_up","title":"?"}
    ]}"#;

    fn list() -> KnownDiscoveries {
        parse_known_discoveries(FILE.as_bytes()).unwrap()
    }

    fn v2() -> KnownDiscoveries {
        parse_known_discoveries(V2.as_bytes()).unwrap()
    }

    #[test]
    fn a_version_1_list_keeps_only_untested_entries_and_counts_the_rest() {
        let list = list();
        assert_eq!(list.len(), 2);
        assert_eq!(list.skipped, 2);
        assert!(
            list.search("", 10)
                .iter()
                .all(|entry| entry.tier() == Some(Tier::KnownUntested))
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
    fn every_tier_is_kept_shown_best_first_and_an_unknown_tier_is_counted() {
        let list = v2();
        assert_eq!(list.len(), 4);
        assert_eq!(list.skipped, 1);
        let tiers: Vec<_> = list
            .for_game("Mega Drive", "Addams Family, The (USA) (Beta)")
            .iter()
            .map(|entry| entry.tier().unwrap())
            .collect();
        // The research note names the game differently but carries the exact
        // file name, so it is found too; verified comes first, untested last.
        assert_eq!(
            tiers,
            [
                Tier::Verified,
                Tier::ResearchNote,
                Tier::Lead,
                Tier::KnownUntested
            ]
        );
    }

    #[test]
    fn readable_instructions_and_the_revision_survive_and_are_searchable() {
        let list = v2();
        let verified = list.search("room warp", 5);
        assert_eq!(verified[0].text, "Pause, then A+B.");
        assert_eq!(verified[0].revision, "USA beta");
        assert_eq!(verified[0].code(), None);
        // The revision hash and the steps are searchable too.
        assert_eq!(list.search("34deb427", 5).len(), 1);
        assert_eq!(list.search("pause then", 5).len(), 1);
        assert_eq!(Tier::Verified.label(), "Verified");
    }

    #[test]
    fn only_a_complete_matching_sha1_is_exact_and_a_partial_one_is_never_exact() {
        let entry = |sha1: &str| KnownDiscovery {
            sha1: sha1.to_string(),
            ..serde_json::from_str(r#"{"id":"x","system":"s","game":"g"}"#).unwrap()
        };
        let file = "34DEB427AAAA1111222233334444555566667777";
        let lower = file.to_lowercase();
        assert_eq!(entry(&lower).fit(Some(file)), Fit::Exact);
        assert_eq!(
            entry("34deb427aaaa1111222233334444555566667778").fit(Some(file)),
            Fit::Other
        );
        // A prefix of the file's hash is only a possible match; a different
        // prefix is another revision.
        assert_eq!(entry("34deb427").fit(Some(file)), Fit::Partial);
        assert_eq!(entry(&lower[..39]).fit(Some(file)), Fit::Partial);
        assert_eq!(entry("34deb428").fit(Some(file)), Fit::Other);
        // Too short, not hex, no entry hash or no (complete) file hash: unchecked.
        assert_eq!(entry("34deb4").fit(Some(file)), Fit::Unchecked);
        assert_eq!(entry(&"z".repeat(40)).fit(Some(file)), Fit::Unchecked);
        assert_eq!(entry("").fit(Some(file)), Fit::Unchecked);
        assert_eq!(entry(&lower).fit(None), Fit::Unchecked);
        assert_eq!(entry(&lower).fit(Some("34deb427")), Fit::Unchecked);
    }

    #[test]
    fn a_wrong_version_or_a_non_list_is_refused_clearly() {
        assert_eq!(
            parse_known_discoveries(br#"{"version":3,"entries":[]}"#),
            Err(KnownDiscoveriesError::UnsupportedVersion(3))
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

    /// Reads a real list when `KNOWN_DISCOVERIES_FILE` names one (run by hand:
    /// `cargo test ... -- --ignored`); nothing from it is kept in the repository.
    #[test]
    #[ignore]
    fn a_real_list_loads_with_nothing_skipped() {
        let Some(path) = std::env::var_os("KNOWN_DISCOVERIES_FILE") else {
            return;
        };
        let list = load_known_discoveries(Path::new(&path)).unwrap();
        assert!(!list.is_empty());
        assert_eq!(list.skipped, 0, "entries the loader did not understand");
    }
}
