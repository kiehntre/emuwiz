//! Choosing the edition One per Game shows first.
//!
//! The same tier runners the Playing Library export uses, in the order the
//! owner approved for the library view (2026-11-28). The export's own order
//! is [`super::elect_family`] and is unchanged.
//!
//! Every tier is a plain comparison; the first one that separates the
//! editions decides. Editions nothing separates stay tied: there is no
//! alphabetical or arbitrary fallback.

use super::model::RevisionNumber;
use super::{run_rank_tier, run_revision_tier};
use crate::editions::tokens::{EditionClass, EditionTokens};

/// The comparison that separated two editions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Criterion {
    /// Missing files or discs.
    Playable,
    DumpQuality,
    /// The optional preference for an English fan translation.
    EnglishTranslation,
    Official,
    Language,
    ReRelease,
    Region,
    Revision,
    Parent,
}

/// Whether an edition's files are all there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Playability {
    /// Complete, or nothing known to be missing.
    Present,
    /// Nothing is known to be missing, but a file differs from what the
    /// emulator lists or was never checked.
    Uncertain,
    /// A disc or required file is missing, or two files claim one disc.
    Incomplete,
    /// The installed emulator does not know it or says it does not work.
    DoesNotRun,
    Unavailable,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub name: String,
    pub tokens: EditionTokens,
    pub playability: Playability,
    /// The catalogue declares this dump bad or uncertain.
    pub catalogue_bad_dump: bool,
    /// The catalogue's own main release of the family.
    pub is_parent: bool,
    /// The file is verified against a catalogue.
    pub verified: bool,
    /// An arcade set: an unmarked one is MAME's general release, so it ranks
    /// after the listed regions but before Japan.
    pub arcade: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ElectionPreferences {
    /// Prefer a verified, complete English fan translation when no official
    /// English release of the game is owned. Off by default.
    pub prefer_english_translations: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Election {
    /// Positions still equal after every comparison: one, or a tie.
    pub winners: Vec<usize>,
    /// The comparison that made the last cut.
    pub decided_by: Option<Criterion>,
    /// For every position: what ruled it out.
    pub ruled_out_by: Vec<Option<Criterion>>,
}

/// Stated English and "not stated, region usually English" rank together;
/// then not stated; then another stated language.
pub fn language_rank(tokens: &EditionTokens) -> usize {
    if tokens.states_language("en") || tokens.usually_english() {
        0
    } else if tokens.languages.is_empty() {
        1
    } else {
        2
    }
}

const REGION_ORDER: &[&str] = &["Europe", "World", "USA", "Japan"];

/// Europe, World, USA, Japan, then the rest. The United Kingdom counts as
/// Europe; a single continental country does not.
pub fn region_rank(tokens: &EditionTokens, arcade: bool) -> usize {
    if arcade && tokens.regions.is_empty() {
        return 5; // after USA, before Japan
    }
    2 * tokens
        .regions
        .iter()
        .map(|region| match region.as_str() {
            "United Kingdom" => 0,
            "North America" => 2, // ranked with USA
            other => REGION_ORDER
                .iter()
                .position(|known| *known == other)
                .unwrap_or(REGION_ORDER.len()),
        })
        .min()
        .unwrap_or(REGION_ORDER.len())
}

fn official_rank(tokens: &EditionTokens) -> usize {
    tokens.class as usize
}

/// A dump the catalogue or the name says is bad ranks below the others, and
/// a name marked verified good above an unmarked one.
fn dump_rank(candidate: &Candidate) -> usize {
    if candidate.catalogue_bad_dump || candidate.tokens.bad_dump {
        2
    } else if candidate.tokens.good_dump {
        0
    } else {
        1
    }
}

fn eligible_translation(candidate: &Candidate) -> bool {
    candidate.tokens.class == EditionClass::Translation
        && candidate.tokens.translation_language.as_deref() == Some("en")
        && candidate.verified
        && candidate.playability == Playability::Present
        && dump_rank(candidate) < 2
}

pub fn elect(candidates: &[Candidate], preferences: ElectionPreferences) -> Election {
    let mut survivors: Vec<usize> = (0..candidates.len()).collect();
    let mut ruled_out_by = vec![None; candidates.len()];
    let mut decided_by = None;
    let name_of = |position: usize| candidates[position].name.clone();
    // Narration is written by the caller from `ruled_out_by`, in the reader's
    // words, so the runners' own text is dropped.
    let mut reasons: Vec<Vec<String>> = vec![Vec::new(); candidates.len()];
    let mut steps = Vec::new();

    let official_english = candidates.iter().any(|candidate| {
        candidate.tokens.class == EditionClass::Official && language_rank(&candidate.tokens) == 0
    });
    let translations = preferences.prefer_english_translations && !official_english;

    type Rank<'a> = Box<dyn Fn(usize) -> usize + 'a>;
    let tiers: Vec<(Criterion, Rank<'_>)> = vec![
        (
            Criterion::Playable,
            Box::new(|p: usize| candidates[p].playability as usize),
        ),
        (
            Criterion::DumpQuality,
            Box::new(|p: usize| dump_rank(&candidates[p])),
        ),
        (
            Criterion::EnglishTranslation,
            Box::new(move |p: usize| {
                usize::from(!(translations && eligible_translation(&candidates[p])))
            }),
        ),
        (
            Criterion::Official,
            Box::new(|p: usize| official_rank(&candidates[p].tokens)),
        ),
        (
            Criterion::Language,
            Box::new(|p: usize| language_rank(&candidates[p].tokens)),
        ),
        (
            Criterion::ReRelease,
            Box::new(|p: usize| {
                usize::from(candidates[p].tokens.rerelease || candidates[p].tokens.alternate)
            }),
        ),
        (
            Criterion::Region,
            Box::new(|p: usize| region_rank(&candidates[p].tokens, candidates[p].arcade)),
        ),
        (Criterion::Revision, Box::new(|_| 0)),
        (
            Criterion::Parent,
            Box::new(|p: usize| usize::from(!candidates[p].is_parent)),
        ),
    ];
    for (criterion, rank) in &tiers {
        let before = survivors.clone();
        if *criterion == Criterion::Revision {
            // Revisions are only comparable inside one region's releases, and
            // a name that contradicts itself cannot decide anything.
            let comparable = survivors.windows(2).all(|pair| {
                candidates[pair[0]].tokens.regions == candidates[pair[1]].tokens.regions
            }) && survivors
                .iter()
                .all(|p| !candidates[*p].tokens.contradictory_revision);
            if comparable && survivors.len() > 1 {
                run_revision_tier(
                    &mut survivors,
                    &mut reasons,
                    &mut steps,
                    &name_of,
                    |p| -> Option<RevisionNumber> { candidates[p].tokens.revision },
                );
            }
        } else {
            run_rank_tier(
                "edition",
                true,
                &mut survivors,
                &mut reasons,
                &mut steps,
                rank,
                |_| String::new(),
                "ranked below another edition",
                &name_of,
            );
        }
        if survivors.len() < before.len() {
            decided_by = Some(*criterion);
            for position in before {
                if !survivors.contains(&position) {
                    ruled_out_by[position] = Some(*criterion);
                }
            }
        }
    }
    Election {
        winners: survivors,
        decided_by,
        ruled_out_by,
    }
}
