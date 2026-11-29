//! One per Game: which library files are editions of the same game, and
//! which edition to show first.
//!
//! Read-only. Grouping never renames, moves or removes a file, writes no
//! identity, and is never input to a duplicate or repair decision.
//!
//! # What may group two files
//!
//! * **Catalogue families.** The file is verified against a catalogue entry,
//!   and that catalogue itself links the entries (parent/clone). Verifying a
//!   file says what the file *is*; the link says which releases the catalogue
//!   considers the same game. They are separate facts and are shown apart.
//! * **Arcade families.** MAME's own parent/clone data for an audited set. The
//!   audit says the set is complete, not that its contents are verified.
//! * **Suggested groups.** Names only. Off unless asked for, always labelled,
//!   never saved, and never able to change the choice in a catalogue family.
//!
//! Anything ambiguous stays on its own.

pub mod arcade;
pub mod load;
pub mod preferences;
pub mod tokens;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::dat::dependency::graph::DependencyGraph;
use crate::dat::model::DatGameEntry;
use crate::playing_library::one_per_game::{
    Candidate, Criterion, Election, ElectionPreferences, Playability, elect, language_rank,
};
use crate::playing_library::resolve_family_root;
use tokens::{DiscToken, EditionClass, EditionTokens, edition_tokens};

/// One catalogue entry a file is verified against, from current evidence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VerifiedEntry {
    pub source_id: String,
    pub game_name: String,
    pub rom_name: Option<String>,
    /// The checked content of the file.
    pub sha1: Option<String>,
}

/// An audited arcade set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArcadeSetFile {
    pub set_name: String,
    pub complete: bool,
    /// The catalogue audit found every set it depends on.
    pub dependencies: bool,
}

/// One library file, as the library already knows it.
#[derive(Debug, Clone)]
pub struct GameInput {
    pub id: i64,
    /// File name without its extension.
    pub file_stem: String,
    /// Orders copies of one edition; nothing else.
    pub path: std::path::PathBuf,
    pub platform: Option<String>,
    pub missing: bool,
    pub verified: Vec<VerifiedEntry>,
}

/// The parts of a catalogue that grouping needs.
#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    /// The catalogue's own name, not the local source id.
    pub name: String,
    entries: Vec<CatalogueEntry>,
    by_name: HashMap<String, Option<usize>>,
    /// Discs each edition has, by edition key.
    disc_totals: HashMap<String, u32>,
}

#[derive(Debug, Clone)]
struct CatalogueEntry {
    name: String,
    id: Option<String>,
    root: usize,
    bad_dump: bool,
}

impl Catalogue {
    pub fn from_games(name: String, games: &[DatGameEntry]) -> Self {
        let graph = DependencyGraph::build(games);
        let mut by_name: HashMap<String, Option<usize>> = HashMap::with_capacity(games.len());
        let mut disc_totals: HashMap<String, u32> = HashMap::new();
        let mut entries = Vec::with_capacity(games.len());
        for (index, game) in games.iter().enumerate() {
            by_name
                .entry(game.name.clone())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(index));
            let tokens = edition_tokens(&game.name);
            if let Some(disc) = &tokens.disc {
                let total = disc_totals.entry(tokens.edition_key).or_default();
                *total = (*total).max(disc.number);
            }
            entries.push(CatalogueEntry {
                name: game.name.clone(),
                id: game.id.clone(),
                root: resolve_family_root(&graph, index),
                bad_dump: game.roms.iter().any(|rom| {
                    rom.status.as_deref().map(str::trim).is_some_and(|status| {
                        !status.is_empty()
                            && !status.eq_ignore_ascii_case("good")
                            && !status.eq_ignore_ascii_case("verified")
                    })
                }),
            });
        }
        Self {
            name,
            entries,
            by_name,
            disc_totals,
        }
    }
}

/// MAME's own facts about one set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArcadeSet {
    pub description: Option<String>,
    pub manufacturer: Option<String>,
    pub clone_of: Option<String>,
    /// BIOS and device sets are never games.
    pub is_game: bool,
    pub mame_version: String,
    /// Digest of the sorted member checksums.
    pub content: Option<String>,
}

/// Everything grouping reads besides the files themselves.
#[derive(Debug, Clone, Default)]
pub struct Evidence {
    pub catalogues: HashMap<String, Catalogue>,
    pub arcade_files: HashMap<i64, ArcadeSetFile>,
    pub arcade_sets: HashMap<String, ArcadeSet>,
    /// The installed MAME's version and what it needs per set. Absent when no
    /// MAME is set up or it could not be asked.
    pub installed_mame: Option<String>,
    pub arcade_checks: HashMap<String, arcade::ArcadeCheck>,
    /// Problems worth telling the user: a catalogue that could not be read.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {
    pub suggested: bool,
    pub election: ElectionPreferences,
}

/// What ties the editions of one game together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum WorkKind {
    /// A catalogue's parent/clone links between verified files.
    Catalogue,
    /// MAME parent/clone data between audited sets.
    Arcade,
    /// Similar names only.
    Suggested,
}

/// How EmuWiz knows what one file is. Never added into one "verified" total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FileEvidence {
    /// Content verified against a catalogue.
    Verified,
    /// The arcade set's files are all there; contents are not verified.
    ArcadeSet,
    /// Grouped by name only.
    SuggestedName,
    /// Same name as another copy. Not checked.
    SuspectedCopy,
}

/// Why a file is shown on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Alone {
    OnlyEdition,
    NoPlatform,
    NotVerified,
    /// Verified, but the catalogue publishes no links (or cannot be read).
    NoLinks,
    /// Verified against more than one catalogue that links games.
    SeveralCatalogues,
    ArcadeNotAudited,
    ArcadeNotAGame,
    /// The name matches more than one game.
    Ambiguous,
    /// The name does not say enough to suggest a group.
    UnclearName,
}

impl Alone {
    pub fn label(self) -> &'static str {
        match self {
            Self::OnlyEdition => "Only edition in your library",
            Self::NoPlatform => "No system set",
            Self::NotVerified => "Not verified against a catalogue",
            Self::NoLinks => "Its catalogue does not link releases of a game",
            Self::SeveralCatalogues => "Verified by several catalogues that link games differently",
            Self::ArcadeNotAudited => "Arcade set not audited",
            Self::ArcadeNotAGame => "BIOS, device or other non-game set",
            Self::Ambiguous => "The name matches more than one game",
            Self::UnclearName => "The name does not say enough",
        }
    }
}

/// Identifies a game across restarts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct WorkRef {
    pub platform: String,
    /// `catalogue` or `mame`.
    pub kind: String,
    /// The catalogue's name; "MAME" for arcade.
    pub catalogue: String,
    pub root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<String>,
}

impl WorkRef {
    /// The same game: same system and catalogue, and the catalogue's own id
    /// for it (its name only where the catalogue publishes no id).
    pub fn same_work(&self, other: &Self) -> bool {
        self.platform == other.platform
            && self.kind == other.kind
            && self.catalogue == other.catalogue
            && match (&self.root_id, &other.root_id) {
                (Some(left), Some(right)) => left == right,
                _ => self.root == other.root,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionFile {
    pub game: i64,
    pub evidence: FileEvidence,
    /// Which part of the edition this file is. Files with the same part are
    /// copies of each other.
    pub part: String,
    pub disc: Option<DiscToken>,
    pub missing: bool,
}

#[derive(Debug, Clone)]
pub struct Edition {
    pub name: String,
    pub tokens: EditionTokens,
    /// Discs in order; copies of one part next to each other.
    pub files: Vec<EditionFile>,
    pub playability: Playability,
    /// Two different files claim the same disc.
    pub duplicate_disc: bool,
    /// The catalogue's main release.
    pub is_parent: bool,
    pub evidence: FileEvidence,
    pub bad_dump: bool,
    /// What the files must still contain for a saved choice to apply.
    pub content: Vec<String>,
    /// Can win. False for a suggested edition in a catalogue family.
    electable: bool,
}

impl Edition {
    pub fn first_game(&self) -> i64 {
        self.files[0].game
    }

    /// Files beyond one per part.
    pub fn extra_copies(&self) -> usize {
        let parts: BTreeSet<&str> = self.files.iter().map(|file| file.part.as_str()).collect();
        self.files.len() - parts.len()
    }
}

#[derive(Debug, Clone)]
pub struct Work {
    pub kind: WorkKind,
    pub platform: String,
    pub title: String,
    /// `None` for a suggested group: its choices are never saved.
    pub work_ref: Option<WorkRef>,
    pub editions: Vec<Edition>,
    pub election: Election,
    /// A choice the user made, by edition position.
    pub chosen: Option<usize>,
}

impl Work {
    /// The editions shown as rows: the choice, the winner, or every tied one.
    pub fn shown(&self) -> Vec<usize> {
        match self.chosen {
            Some(chosen) => vec![chosen],
            None => self.election.winners.clone(),
        }
    }

    pub fn is_tie(&self) -> bool {
        self.chosen.is_none() && self.election.winners.len() > 1
    }

    pub fn file_count(&self) -> usize {
        self.editions
            .iter()
            .map(|edition| edition.files.len())
            .sum()
    }

    /// Files that are in the group by name only.
    pub fn by_name(&self) -> usize {
        self.editions
            .iter()
            .flat_map(|edition| &edition.files)
            .filter(|file| file.evidence > FileEvidence::ArcadeSet)
            .count()
    }

    pub fn edition_of(&self, game: i64) -> Option<usize> {
        self.editions
            .iter()
            .position(|edition| edition.files.iter().any(|file| file.game == game))
    }

    /// One sentence: why this version is shown first.
    pub fn reason(&self) -> String {
        if self.chosen.is_some() {
            return "You chose this version.".into();
        }
        if self.editions.len() == 1 {
            return "The only edition in your library.".into();
        }
        if self.is_tie() {
            return "Nothing separates these versions, so all of them are shown.".into();
        }
        let Some(criterion) = self.election.decided_by else {
            return if self.by_name() > 0 {
                "Shown first because it is the only version verified against its catalogue; the others are grouped by name.".into()
            } else {
                String::new()
            };
        };
        let winner = &self.editions[self.election.winners[0]];
        match criterion {
            Criterion::Playable => {
                "Shown first because the other versions have missing, different or unchecked files, or do not run.".into()
            }
            Criterion::DumpQuality => {
                "Shown first because the other versions are marked as bad or uncertain copies."
                    .into()
            }
            Criterion::EnglishTranslation => {
                "Shown first because you prefer a verified English translation when there is no official English release.".into()
            }
            Criterion::Official => format!(
                "Shown first because it is the preferred kind of release: {}.",
                winner.tokens.class.label().to_lowercase()
            ),
            Criterion::Language if winner.tokens.states_language("en") => {
                "Shown first because it is in English.".into()
            }
            Criterion::Language if winner.tokens.usually_english() => {
                "Shown first because of its region. Its language is not stated.".into()
            }
            Criterion::Language => "Shown first because of its language.".into(),
            Criterion::ReRelease => {
                "Shown first because it is the original release, not a re-release or alternate."
                    .into()
            }
            Criterion::Region => match winner.tokens.regions.first() {
                Some(region) => format!("Shown first because of its region: {region}."),
                None => "Shown first because of its region.".into(),
            },
            Criterion::Revision => "Shown first because it is the newest revision.".into(),
            Criterion::Parent => {
                "Shown first because the catalogue lists it as the main release.".into()
            }
        }
    }

    /// One line: why this edition is not the one shown first.
    pub fn not_chosen(&self, edition: usize) -> Option<&'static str> {
        if self.shown().contains(&edition) {
            return None;
        }
        if !self.editions[edition].electable {
            return Some("Not shown first: grouped by name only");
        }
        if self.chosen.is_some() && self.election.winners.contains(&edition) {
            return Some("Automatic choice; you chose another version");
        }
        Some(match self.election.ruled_out_by[edition]? {
            Criterion::Playable
                if self.editions[edition].playability == Playability::DoesNotRun =>
            {
                "Not shown first: the installed MAME does not run it"
            }
            Criterion::Playable if self.editions[edition].playability == Playability::Uncertain => {
                "Not shown first: files differ from what the installed MAME expects, or were not checked"
            }
            Criterion::Playable => "Not shown first: files are missing",
            Criterion::DumpQuality => "Not shown first: marked as a bad or uncertain copy",
            Criterion::EnglishTranslation => {
                "Not shown first: you prefer a verified English translation"
            }
            Criterion::Official => match self.editions[edition].tokens.class {
                EditionClass::Official => "Not shown first: another kind of release is preferred",
                EditionClass::Unlicensed => "Not shown first: unlicensed release",
                EditionClass::PreRelease => "Not shown first: pre-release",
                EditionClass::Translation => "Not shown first: fan translation",
                EditionClass::Hack => "Not shown first: hack or modified copy",
                EditionClass::Pirate => "Not shown first: pirate release",
            },
            Criterion::Language if language_rank(&self.editions[edition].tokens) == 1 => {
                "Not shown first: language not stated"
            }
            Criterion::Language => "Not shown first: another language",
            Criterion::ReRelease => "Not shown first: re-release or alternate",
            Criterion::Region => "Not shown first: a preferred region is available",
            Criterion::Revision => "Not shown first: a newer revision is available",
            Criterion::Parent => "Not shown first: not the catalogue's main release",
        })
    }
}

/// The language an edition states, in words. An unstated language is always
/// called unstated.
pub fn language_text(tokens: &EditionTokens) -> String {
    if let Some(language) = &tokens.translation_language
        && tokens.class == EditionClass::Translation
    {
        return format!("Translated ({language})");
    }
    if tokens.languages.is_empty() {
        "Language not stated".into()
    } else {
        tokens.languages.join(", ")
    }
}

/// Counts for one system. The file counts add up to `files`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemCounts {
    pub files: usize,
    /// Rows One per Game shows.
    pub rows: usize,
    pub catalogue_families: usize,
    pub arcade_families: usize,
    pub suggested_groups: usize,
    pub ties: usize,
    /// Files grouped with another file, by how EmuWiz knows them.
    pub grouped: BTreeMap<FileEvidence, usize>,
    /// Files on their own, by reason.
    pub alone: BTreeMap<Alone, usize>,
}

#[derive(Debug, Clone, Default)]
pub struct EditionIndex {
    pub works: Vec<Work>,
    by_game: HashMap<i64, usize>,
    alone: HashMap<i64, Alone>,
    pub systems: BTreeMap<String, SystemCounts>,
    /// Saved choices that do not apply now, and why.
    pub pin_problems: Vec<preferences::PinProblem>,
    /// Saved choices whose catalogue entry was renamed; content is unchanged.
    pub renamed_pins: Vec<String>,
}

pub const NO_PLATFORM: &str = "No system";

impl EditionIndex {
    pub fn work(&self, game: i64) -> Option<&Work> {
        self.by_game.get(&game).map(|index| &self.works[*index])
    }

    pub fn work_index(&self, game: i64) -> Option<usize> {
        self.by_game.get(&game).copied()
    }

    pub fn alone_reason(&self, game: i64) -> Option<Alone> {
        self.alone.get(&game).copied()
    }

    /// Recounts after a choice changed which rows are shown.
    pub fn recount(&mut self) {
        for counts in self.systems.values_mut() {
            *counts = SystemCounts {
                files: counts.files,
                alone: std::mem::take(&mut counts.alone),
                ..SystemCounts::default()
            };
            counts.rows = counts.alone.values().sum();
        }
        for work in &self.works {
            let counts = self.systems.entry(work.platform.clone()).or_default();
            counts.rows += work.shown().len();
            counts.ties += usize::from(work.is_tie());
            match work.kind {
                WorkKind::Catalogue => counts.catalogue_families += 1,
                WorkKind::Arcade => counts.arcade_families += 1,
                WorkKind::Suggested => counts.suggested_groups += 1,
            }
            for file in work.editions.iter().flat_map(|edition| &edition.files) {
                *counts.grouped.entry(file.evidence).or_default() += 1;
            }
        }
    }
}

/// A file placed in an edition of a work, before editions are assembled.
struct Placed<'a> {
    input: &'a GameInput,
    edition: String,
    display: String,
    part: String,
    tokens: EditionTokens,
    evidence: FileEvidence,
    complete: bool,
    /// What the installed emulator says; `None` when it was not asked.
    runs: Option<Playability>,
    disc_total: Option<u32>,
    is_parent: bool,
    bad_dump: bool,
    content: Option<String>,
}

struct Draft<'a> {
    kind: WorkKind,
    platform: String,
    title: String,
    work_ref: Option<WorkRef>,
    placed: Vec<Placed<'a>>,
}

/// Systems whose names are never used to suggest a group.
fn no_suggestions(platform: &str) -> bool {
    // Arcade sets are grouped by MAME data only. ZX Spectrum name grouping
    // waits for catalogue identification (owner decision 2026-11-28).
    platform.eq_ignore_ascii_case("arcade") || platform.eq_ignore_ascii_case("zx spectrum")
}

/// The edition name without its extra disc-only spacing, for comparison.
fn fold(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The game a file name suggests, or `None` when it does not say enough.
fn suggested_key(stem: &str, tokens: &EditionTokens) -> Option<String> {
    if tokens.title.is_empty() {
        return None;
    }
    if let Some(key) = tokens::tosec_key(stem) {
        return Some(format!("t\u{0}{key}"));
    }
    (!tokens.regions.is_empty()).then(|| format!("c\u{0}{}", fold(&tokens.title)))
}

/// Groups the library. Pure: no file, database or network access.
pub fn build_index(
    games: &[GameInput],
    evidence: &Evidence,
    options: Options,
    pins: &[preferences::Pin],
) -> EditionIndex {
    let mut index = EditionIndex::default();
    let mut drafts: BTreeMap<String, Draft<'_>> = BTreeMap::new();
    let mut unplaced: Vec<(&GameInput, Alone)> = Vec::new();
    for game in games {
        let system = game.platform.as_deref().unwrap_or(NO_PLATFORM);
        index.systems.entry(system.to_string()).or_default().files += 1;
        let Some(platform) = game.platform.as_deref() else {
            unplaced.push((game, Alone::NoPlatform));
            continue;
        };
        if platform.eq_ignore_ascii_case("arcade") {
            match place_arcade(game, platform, evidence, &mut drafts) {
                Ok(()) => {}
                Err(reason) => unplaced.push((game, reason)),
            }
            continue;
        }
        match place_verified(game, platform, evidence, &mut drafts) {
            Ok(()) => {}
            Err(reason) => unplaced.push((game, reason)),
        }
    }
    if options.suggested {
        unplaced = place_suggested(unplaced, &mut drafts);
    }
    for (game, reason) in unplaced {
        let system = game.platform.as_deref().unwrap_or(NO_PLATFORM);
        index.alone.insert(game.id, reason);
        *index
            .systems
            .entry(system.to_string())
            .or_default()
            .alone
            .entry(reason)
            .or_default() += 1;
    }
    for mut draft in drafts.into_values() {
        // A group the catalogue alone would not make is a suggestion.
        if draft.kind == WorkKind::Catalogue
            && draft.placed.len() > 1
            && draft
                .placed
                .iter()
                .filter(|placed| placed.evidence == FileEvidence::Verified)
                .count()
                < 2
        {
            draft.kind = WorkKind::Suggested;
            draft.work_ref = None;
        }
        if draft.placed.len() == 1 {
            let game = draft.placed[0].input;
            index.alone.insert(game.id, Alone::OnlyEdition);
            *index
                .systems
                .entry(draft.platform)
                .or_default()
                .alone
                .entry(Alone::OnlyEdition)
                .or_default() += 1;
            continue;
        }
        let work = assemble(draft, options.election);
        let at = index.works.len();
        for file in work.editions.iter().flat_map(|edition| &edition.files) {
            index.by_game.insert(file.game, at);
        }
        index.works.push(work);
    }
    preferences::apply_pins(&mut index, pins);
    index.recount();
    index
}

fn place_arcade<'a>(
    game: &'a GameInput,
    platform: &str,
    evidence: &Evidence,
    drafts: &mut BTreeMap<String, Draft<'a>>,
) -> Result<(), Alone> {
    let file = evidence
        .arcade_files
        .get(&game.id)
        .ok_or(Alone::ArcadeNotAudited)?;
    let set = evidence
        .arcade_sets
        .get(&file.set_name)
        .ok_or(Alone::ArcadeNotAudited)?;
    if !set.is_game {
        return Err(Alone::ArcadeNotAGame);
    }
    let mut root = file.set_name.as_str();
    let mut seen = BTreeSet::new();
    while let Some(parent) = evidence
        .arcade_sets
        .get(root)
        .and_then(|set| set.clone_of.as_deref())
    {
        if !seen.insert(root) {
            return Err(Alone::Ambiguous);
        }
        root = parent;
    }
    let draft = drafts
        .entry(format!("m\u{0}{platform}\u{0}{root}"))
        .or_insert_with(|| Draft {
            kind: WorkKind::Arcade,
            platform: platform.to_string(),
            title: evidence
                .arcade_sets
                .get(root)
                .and_then(|set| set.description.clone())
                .unwrap_or_else(|| root.to_string()),
            work_ref: Some(WorkRef {
                platform: platform.to_string(),
                kind: "mame".into(),
                catalogue: "MAME".into(),
                root: root.to_string(),
                root_id: None,
            }),
            placed: Vec::new(),
        });
    draft.placed.push(Placed {
        input: game,
        edition: file.set_name.clone(),
        display: match &set.description {
            Some(description) => format!("{description} [{}]", file.set_name),
            None => file.set_name.clone(),
        },
        part: String::new(),
        tokens: arcade::arcade_tokens(
            set.description.as_deref().unwrap_or(&file.set_name),
            set.manufacturer.as_deref(),
        ),
        evidence: FileEvidence::ArcadeSet,
        complete: file.complete,
        runs: arcade_runs(evidence, file),
        disc_total: None,
        is_parent: root == file.set_name,
        bad_dump: false,
        content: set
            .content
            .as_ref()
            .map(|digest| format!("mame-members:{digest}")),
    });
    Ok(())
}

/// What an arcade set can do. The installed MAME's own needs decide when it
/// could be asked; the catalogue's completeness only otherwise.
fn arcade_runs(evidence: &Evidence, file: &ArcadeSetFile) -> Option<Playability> {
    if evidence.installed_mame.is_none() {
        return (!file.dependencies).then_some(Playability::Incomplete);
    }
    let check = evidence.arcade_checks.get(&file.set_name)?;
    Some(if check.can_play() {
        if check.differing_roms > 0 || !check.unchecked.is_empty() {
            Playability::Uncertain
        } else {
            Playability::Present
        }
    } else if check.known && check.runnable && !check.not_working && !check.seen_failing {
        Playability::Incomplete
    } else {
        Playability::DoesNotRun
    })
}

fn place_verified<'a>(
    game: &'a GameInput,
    platform: &str,
    evidence: &Evidence,
    drafts: &mut BTreeMap<String, Draft<'a>>,
) -> Result<(), Alone> {
    if game.verified.is_empty() {
        return Err(Alone::NotVerified);
    }
    let linked: Vec<&VerifiedEntry> = game
        .verified
        .iter()
        .filter(|entry| evidence.catalogues.contains_key(&entry.source_id))
        .collect();
    let entry = match linked.as_slice() {
        [] => return Err(Alone::NoLinks),
        [one] => *one,
        _ => return Err(Alone::SeveralCatalogues),
    };
    let catalogue = &evidence.catalogues[&entry.source_id];
    let Some(Some(at)) = catalogue.by_name.get(&entry.game_name).copied() else {
        return Err(Alone::NoLinks);
    };
    let record = &catalogue.entries[at];
    let root = &catalogue.entries[record.root];
    let tokens = edition_tokens(&record.name);
    let root_tokens = edition_tokens(&root.name);
    // Every disc of one release has its own entry and its own parent link;
    // the release is one game whichever disc is looked at.
    let root_key = root_tokens.edition_key.clone();
    let source = &entry.source_id;
    let draft = drafts
        .entry(format!("v\u{0}{platform}\u{0}{source}\u{0}{root_key}"))
        .or_insert_with(|| Draft {
            kind: WorkKind::Catalogue,
            platform: platform.to_string(),
            title: root_tokens.title.clone(),
            work_ref: Some(WorkRef {
                platform: platform.to_string(),
                kind: "catalogue".into(),
                catalogue: catalogue.name.clone(),
                root: root_key.clone(),
                // Each disc has an id of its own, so a disc release is
                // known by name.
                root_id: root.id.clone().filter(|_| root_tokens.disc.is_none()),
            }),
            placed: Vec::new(),
        });
    draft.placed.push(Placed {
        input: game,
        edition: tokens.edition_key.clone(),
        display: tokens.edition_key.clone(),
        part: format!(
            "{}\u{0}{}",
            record.name,
            entry.rom_name.as_deref().unwrap_or_default()
        ),
        disc_total: tokens
            .disc
            .as_ref()
            .and_then(|_| catalogue.disc_totals.get(&tokens.edition_key).copied()),
        is_parent: tokens.edition_key == root_key,
        tokens,
        evidence: FileEvidence::Verified,
        complete: true,
        runs: None,
        bad_dump: record.bad_dump,
        content: entry
            .sha1
            .as_deref()
            .map(|sha1| format!("sha1:{}", sha1.to_ascii_lowercase())),
    });
    Ok(())
}

/// Adds name-only groups. Returns the files still on their own.
fn place_suggested<'a>(
    unplaced: Vec<(&'a GameInput, Alone)>,
    drafts: &mut BTreeMap<String, Draft<'a>>,
) -> Vec<(&'a GameInput, Alone)> {
    // The catalogue families each name could mean.
    let mut families: HashMap<(String, String), BTreeSet<String>> = HashMap::new();
    for (key, draft) in drafts.iter() {
        if draft.kind != WorkKind::Catalogue {
            continue;
        }
        for placed in &draft.placed {
            if let Some(name) = suggested_key(&placed.display, &placed.tokens) {
                families
                    .entry((draft.platform.clone(), name))
                    .or_default()
                    .insert(key.clone());
            }
        }
    }
    let mut left = Vec::new();
    for (game, reason) in unplaced {
        let platform = match game.platform.as_deref() {
            Some(platform)
                if matches!(reason, Alone::NotVerified | Alone::NoLinks)
                    && !no_suggestions(platform) =>
            {
                platform
            }
            _ => {
                left.push((game, reason));
                continue;
            }
        };
        let tokens = edition_tokens(&game.file_stem);
        let Some(name) = suggested_key(&game.file_stem, &tokens) else {
            left.push((game, Alone::UnclearName));
            continue;
        };
        let target = match families.get(&(platform.to_string(), name.clone())) {
            Some(found) if found.len() > 1 => {
                left.push((game, Alone::Ambiguous));
                continue;
            }
            Some(found) => found.iter().next().cloned().unwrap_or_default(),
            None => format!("s\u{0}{platform}\u{0}{name}"),
        };
        let draft = drafts.entry(target).or_insert_with(|| Draft {
            kind: WorkKind::Suggested,
            platform: platform.to_string(),
            title: tokens.title.clone(),
            work_ref: None,
            placed: Vec::new(),
        });
        let edition = fold(&tokens.edition_key);
        let same_name = draft
            .placed
            .iter()
            .find(|placed| fold(&placed.edition) == edition);
        let evidence = if same_name.is_some_and(|placed| placed.tokens.disc == tokens.disc) {
            FileEvidence::SuspectedCopy
        } else {
            FileEvidence::SuggestedName
        };
        draft.placed.push(Placed {
            input: game,
            edition: same_name.map_or_else(
                || tokens.edition_key.clone(),
                |placed| placed.edition.clone(),
            ),
            display: tokens.edition_key.clone(),
            part: fold(&game.file_stem),
            disc_total: None,
            is_parent: false,
            tokens,
            evidence,
            complete: true,
            runs: None,
            bad_dump: false,
            content: None,
        });
    }
    left
}

fn assemble(draft: Draft<'_>, preferences: ElectionPreferences) -> Work {
    // Name-only files never outrank a checked one, whatever the group is called.
    let names_compete = draft
        .placed
        .iter()
        .all(|placed| placed.evidence > FileEvidence::ArcadeSet);
    let mut by_edition: BTreeMap<String, Vec<Placed<'_>>> = BTreeMap::new();
    for placed in draft.placed {
        by_edition
            .entry(placed.edition.clone())
            .or_default()
            .push(placed);
    }
    let editions: Vec<Edition> = by_edition
        .into_values()
        .map(|placed| assemble_edition(placed, names_compete))
        .collect();
    let electable: Vec<usize> = (0..editions.len())
        .filter(|at| editions[*at].electable)
        .collect();
    let candidates: Vec<Candidate> = electable
        .iter()
        .map(|at| {
            let edition = &editions[*at];
            Candidate {
                name: edition.name.clone(),
                tokens: edition.tokens.clone(),
                playability: edition.playability,
                catalogue_bad_dump: edition.bad_dump,
                is_parent: edition.is_parent,
                verified: edition.evidence == FileEvidence::Verified,
                arcade: draft.kind == WorkKind::Arcade,
            }
        })
        .collect();
    let among = elect(&candidates, preferences);
    let mut ruled_out_by = vec![None; editions.len()];
    for (position, at) in electable.iter().enumerate() {
        ruled_out_by[*at] = among.ruled_out_by[position];
    }
    Work {
        kind: draft.kind,
        platform: draft.platform,
        title: draft.title,
        work_ref: draft.work_ref,
        editions,
        election: Election {
            winners: among.winners.into_iter().map(|at| electable[at]).collect(),
            decided_by: among.decided_by,
            ruled_out_by,
        },
        chosen: None,
    }
}

fn assemble_edition(mut placed: Vec<Placed<'_>>, names_compete: bool) -> Edition {
    let disc_order = |token: &Option<DiscToken>| {
        token
            .as_ref()
            .map(|disc| (disc.number, disc.side))
            .unwrap_or_default()
    };
    // Verified files lead, then discs in order, then the files on disk first,
    // then a stable order. Copies are all kept.
    placed.sort_by(|left, right| {
        (
            left.evidence,
            disc_order(&left.tokens.disc),
            &left.part,
            left.input.missing,
            &left.input.path,
        )
            .cmp(&(
                right.evidence,
                disc_order(&right.tokens.disc),
                &right.part,
                right.input.missing,
                &right.input.path,
            ))
    });
    let lead = placed[0].evidence;
    let own: Vec<&Placed<'_>> = placed
        .iter()
        .filter(|file| lead > FileEvidence::ArcadeSet || file.evidence <= FileEvidence::ArcadeSet)
        .collect();
    // Different files that claim one disc are never silently resolved.
    let mut claims: BTreeMap<(u32, Option<char>), BTreeSet<&str>> = BTreeMap::new();
    for file in &own {
        if let Some(disc) = &file.tokens.disc {
            let by = if lead <= FileEvidence::ArcadeSet {
                file.part.as_str()
            } else {
                // Two files of one name are not known to be the same disc.
                file.input.path.to_str().unwrap_or(&file.part)
            };
            claims
                .entry((disc.number, disc.side))
                .or_default()
                .insert(by);
        }
    }
    let duplicate_disc = claims.values().any(|by| by.len() > 1);
    let numbers: BTreeSet<u32> = claims.keys().map(|(number, _)| *number).collect();
    let total = own
        .iter()
        .filter_map(|file| {
            file.disc_total
                .into_iter()
                .chain(file.tokens.disc.as_ref().and_then(|disc| disc.total))
                .max()
        })
        .chain(numbers.last().copied())
        .max();
    let discs_whole = total.is_none_or(|total| (1..=total).all(|number| numbers.contains(&number)));
    // A stated side pairs with its other side.
    let sides_whole = numbers.iter().all(|number| {
        let sides: BTreeSet<char> = claims
            .keys()
            .filter(|(of, _)| of == number)
            .filter_map(|(_, side)| *side)
            .collect();
        sides.is_empty() || sides.contains(&'A') && sides.contains(&'B')
    });
    let parts: BTreeSet<&str> = own.iter().map(|file| file.part.as_str()).collect();
    let parts_present = parts.iter().all(|part| {
        own.iter()
            .any(|file| file.part == *part && !file.input.missing)
    });
    let playability = if own.iter().all(|file| file.input.missing) {
        Playability::Unavailable
    } else if let Some(runs) = own.iter().filter_map(|file| file.runs).min() {
        runs
    } else if parts_present
        && discs_whole
        && sides_whole
        && !duplicate_disc
        && own.iter().any(|file| file.complete)
    {
        Playability::Present
    } else {
        Playability::Incomplete
    };
    let mut content: Vec<String> = Vec::new();
    for file in &own {
        match &file.content {
            Some(anchor) if !content.contains(anchor) => content.push(anchor.clone()),
            _ => {}
        }
    }
    // A part without known content leaves nothing to check a choice against.
    if own.iter().any(|file| file.content.is_none()) {
        content.clear();
    }
    content.sort();
    Edition {
        name: placed[0].display.clone(),
        tokens: placed[0].tokens.clone(),
        playability,
        duplicate_disc,
        is_parent: placed[0].is_parent,
        evidence: lead,
        bad_dump: own.iter().any(|file| file.bad_dump),
        content,
        electable: names_compete || lead <= FileEvidence::ArcadeSet,
        files: placed
            .into_iter()
            .map(|file| EditionFile {
                game: file.input.id,
                evidence: file.evidence,
                part: file.part,
                disc: file.tokens.disc,
                missing: file.input.missing,
            })
            .collect(),
    }
}
