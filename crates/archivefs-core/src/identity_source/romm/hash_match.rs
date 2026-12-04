//! Finding the RomM records for a game EmuWiz has already verified, by hash.
//!
//! Path linkage ([`super::linkage`]) only works where RomM and EmuWiz see the
//! same file at mapped paths. A game EmuWiz has verified against a DAT has
//! content hashes that do not depend on where either side keeps the file, so
//! they find the RomM record wherever RomM stores it.
//!
//! RomM's own `GET /api/roms/by-hash` returns a single record even when
//! several share the hash (the same ROM filed under two platforms, say), so
//! it cannot show duplicates. This module indexes the records EmuWiz already
//! imported instead, and reports every record that holds the game.
//!
//! # What the caller supplies
//!
//! [`RommLookupHashes`] are the hashes of the ROM itself as RomM indexes it:
//! for a game inside a `.zip`, the member's hashes (the matched DAT entry's
//! checksums), never the container's. They come from the game's current
//! verified identity and are lookup input only.
//!
//! # Never an authorization
//!
//! A match says which RomM records hold the same content. It never verifies
//! a game, never changes a platform and is never passed to a write as proof.
//! Nothing here writes to RomM or to EmuWiz.

use std::collections::BTreeMap;

use crate::identity_source::model::{ExternalHash, ExternalIdentityRecord, HashAlgorithm};

/// The content hashes of one verified game, as lookup input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RommLookupHashes {
    pub crc32: Option<String>,
    pub md5: Option<String>,
    pub sha1: Option<String>,
    /// The ROM's size in bytes, when known. A CRC32 alone is too weak to
    /// match on; it counts only with an agreeing size.
    pub size_bytes: Option<u64>,
}

impl RommLookupHashes {
    /// The hashes RomM can be searched by, from a game's shared lookup
    /// hashes ([`crate::game_identity_view::GameIdentityView::lookup_hashes`]).
    /// Those describe the ROM itself (never an archive around it), or, for a
    /// disc image verified track by track, the stored file itself
    /// ([`crate::game_identity_view::LookupScope::ContainerFile`]): RomM
    /// hashes the files it stores, so that finds only a copy of the same
    /// file. Either way a hit links to the verified identity, never makes one.
    pub fn from_lookup(hashes: &crate::game_identity_view::LookupHashes) -> Self {
        let value = |algorithm: &str| hashes.value(algorithm).map(str::to_string);
        Self {
            crc32: value("CRC32"),
            md5: value("MD5"),
            sha1: value("SHA-1"),
            size_bytes: hashes.size_bytes,
        }
    }

    fn parsed(&self) -> Vec<ExternalHash> {
        [
            (HashAlgorithm::Sha1, &self.sha1),
            (HashAlgorithm::Md5, &self.md5),
            (HashAlgorithm::Crc32, &self.crc32),
        ]
        .into_iter()
        .filter_map(|(algorithm, value)| {
            value
                .as_deref()
                .and_then(|value| ExternalHash::parse(algorithm, value))
        })
        .collect()
    }
}

/// How a matched record's platform compares with the game's verified one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RommPlatformAgreement {
    Agrees,
    /// RomM files the same content under another platform.
    Differs {
        romm_platform: String,
    },
    /// One side has no platform EmuWiz can compare.
    Unknown,
}

/// One RomM record that holds the game's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RommHashHit<'a> {
    pub record: &'a ExternalIdentityRecord,
    /// The strongest algorithm on which the record and the game agree.
    pub agreed_on: HashAlgorithm,
    pub platform: RommPlatformAgreement,
}

/// Which RomM records hold one verified game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RommHashMatch<'a> {
    /// No RomM record holds this content, or the game has no usable hash.
    None,
    One(RommHashHit<'a>),
    /// Several RomM games hold the same content: duplicates for a person to
    /// review. [`RommHashMatch::preferred`] says which one a display may use.
    Several(Vec<RommHashHit<'a>>),
}

/// What a game may show from RomM once duplicates are taken into account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RommPreferredRecord<'a> {
    /// No RomM record holds the content.
    None,
    /// The record to show.
    Use(RommShownRecord<'a>),
    /// Every RomM game holding the content is filed under another platform
    /// and none has the verified game's title, so none of them is used.
    WrongPlatform,
    /// The RomM games holding the content disagree about which game it is.
    /// None of them is used.
    Conflicting,
}

/// The record a display may show, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RommShownRecord<'a> {
    pub hit: RommHashHit<'a>,
    /// How many RomM games it was chosen among (1 when there was only one).
    pub among: usize,
    /// RomM files the game under another platform than EmuWiz verified.
    /// Shown for its artwork and description only, labelled as such; the
    /// RomM platform is never used for anything.
    pub platform_mismatch: bool,
}

impl<'a> RommHashMatch<'a> {
    /// The record a display may use, by one deterministic rule.
    /// `verified_titles` are the game's verified DAT names.
    ///
    /// 1. Records filed under the game's verified platform (or under one
    ///    EmuWiz cannot compare) are preferred. Only when there are none,
    ///    records under another platform whose title agrees with a verified
    ///    title are used, flagged as a platform mismatch.
    /// 2. The candidates must agree on the game. Records RomM identified
    ///    (with a metadata provider id: IGDB, ScreenScraper, ...) may not
    ///    give two different ids for one provider, and two identified records
    ///    sharing no provider must have the same title. A record RomM did not
    ///    identify says nothing about which game it is and never conflicts.
    ///    On any disagreement none is used.
    /// 3. Of the candidates, the one with the most to show wins: a known
    ///    matching platform first, then a cover, then the most game
    ///    information. Ties go to the lowest RomM id, so the answer never
    ///    depends on import order.
    ///
    /// Display only: the choice never verifies a game, never sets a platform
    /// and never feeds a write, an emulator choice or a grouping.
    pub fn preferred(&self, verified_titles: &[String]) -> RommPreferredRecord<'a> {
        let hits: &[RommHashHit<'a>] = match self {
            Self::None => return RommPreferredRecord::None,
            Self::One(hit) => std::slice::from_ref(hit),
            Self::Several(hits) => hits,
        };
        let (elsewhere, on_platform): (Vec<&RommHashHit<'a>>, Vec<&RommHashHit<'a>>) = hits
            .iter()
            .partition(|hit| matches!(hit.platform, RommPlatformAgreement::Differs { .. }));
        if !on_platform.is_empty() {
            return pick(&on_platform, false);
        }
        let wanted: Vec<String> = verified_titles
            .iter()
            .filter_map(|title| title_key(title))
            .collect();
        let titled: Vec<&RommHashHit<'a>> = elsewhere
            .into_iter()
            .filter(|hit| {
                hit.record
                    .title
                    .as_deref()
                    .and_then(title_key)
                    .is_some_and(|key| wanted.contains(&key))
            })
            .collect();
        if titled.is_empty() {
            return RommPreferredRecord::WrongPlatform;
        }
        pick(&titled, true)
    }
}

/// Step 2 and 3 of [`RommHashMatch::preferred`] over non-empty candidates.
fn pick<'a>(candidates: &[&RommHashHit<'a>], platform_mismatch: bool) -> RommPreferredRecord<'a> {
    let identified: Vec<&ExternalIdentityRecord> = candidates
        .iter()
        .map(|hit| hit.record)
        .filter(|record| !record.metadata_provider_ids.is_empty())
        .collect();
    for (position, first) in identified.iter().enumerate() {
        if identified[position + 1..]
            .iter()
            .any(|second| !same_game(first, second))
        {
            return RommPreferredRecord::Conflicting;
        }
    }
    let Some(best) = candidates.iter().copied().max_by(|left, right| {
        display_score(left)
            .cmp(&display_score(right))
            .then_with(|| game_id_order(right.record).cmp(&game_id_order(left.record)))
    }) else {
        return RommPreferredRecord::None;
    };
    RommPreferredRecord::Use(RommShownRecord {
        hit: best.clone(),
        among: candidates.len(),
        platform_mismatch,
    })
}

/// Whether two identified RomM records describe the same game: equal ids
/// for every metadata provider both name, or, sharing none, the same title.
fn same_game(left: &ExternalIdentityRecord, right: &ExternalIdentityRecord) -> bool {
    let mut shared = false;
    for ours in &left.metadata_provider_ids {
        for theirs in &right.metadata_provider_ids {
            if ours.provider.eq_ignore_ascii_case(&theirs.provider) {
                if ours.id != theirs.id {
                    return false;
                }
                shared = true;
            }
        }
    }
    shared
        || matches!(
            (left.title.as_deref().and_then(title_key), right.title.as_deref().and_then(title_key)),
            (Some(ours), Some(theirs)) if ours == theirs
        )
}

/// A title's comparison key, by the library's existing title rule
/// ([`crate::loose_cartridge::title_key`]: tags in brackets dropped, case and
/// punctuation ignored). That rule takes a file name, so the title is given
/// a placeholder extension to keep a trailing "Bros. 3" whole, and slashes
/// ("AC/DC") are not read as folders.
fn title_key(title: &str) -> Option<String> {
    crate::loose_cartridge::title_key(&format!("{}.title", title.replace(['/', '\\'], " ")))
}

/// Higher is more to show: a known agreeing platform, a cover, then the
/// number of game-information fields present.
fn display_score(hit: &RommHashHit<'_>) -> (bool, bool, usize) {
    let record = hit.record;
    let information = [
        record.synopsis.is_some(),
        !record.genres.is_empty(),
        record.players.is_some(),
        record.rating.is_some(),
        record.release_year.is_some(),
        record.howlongtobeat.is_some(),
        record
            .artwork
            .as_ref()
            .is_some_and(|artwork| !artwork.screenshots.is_empty()),
    ]
    .into_iter()
    .filter(|present| *present)
    .count();
    (
        hit.platform == RommPlatformAgreement::Agrees,
        record.artwork.is_some(),
        information,
    )
}

/// RomM ids are numbers; order them as numbers, any other id after them.
fn game_id_order(record: &ExternalIdentityRecord) -> (bool, u64, &str) {
    match record.provider_game_id.parse::<u64>() {
        Ok(number) => (false, number, ""),
        Err(_) => (true, 0, record.provider_game_id.as_str()),
    }
}

/// The imported RomM records, indexed by content hash.
pub struct RommHashIndex<'a> {
    records: &'a [ExternalIdentityRecord],
    keys: RommHashKeys,
}

impl<'a> RommHashIndex<'a> {
    pub fn of(records: &'a [ExternalIdentityRecord]) -> Self {
        Self {
            records,
            keys: RommHashKeys::of(records),
        }
    }

    /// Every RomM game holding this content. `verified_platform` is the
    /// game's canonical EmuWiz platform, used only to report agreement.
    pub fn find(
        &self,
        hashes: &RommLookupHashes,
        verified_platform: Option<&str>,
    ) -> RommHashMatch<'a> {
        self.keys.find(self.records, hashes, verified_platform)
    }
}

/// [`RommHashIndex`] without the borrow, for a holder that keeps the records
/// itself (a long-lived worker). Only valid for the exact slice it was built
/// from; given any other length it finds nothing rather than guess.
#[derive(Debug, Default)]
pub struct RommHashKeys {
    by_hash: BTreeMap<(HashAlgorithm, String), Vec<usize>>,
    record_count: usize,
}

impl RommHashKeys {
    pub fn of(records: &[ExternalIdentityRecord]) -> Self {
        let mut by_hash: BTreeMap<(HashAlgorithm, String), Vec<usize>> = BTreeMap::new();
        for (position, record) in records.iter().enumerate() {
            for hash in &record.hashes {
                by_hash
                    .entry((hash.algorithm, hash.value.clone()))
                    .or_default()
                    .push(position);
            }
        }
        Self {
            by_hash,
            record_count: records.len(),
        }
    }

    /// As [`RommHashIndex::find`], over the records these keys were built from.
    pub fn find<'r>(
        &self,
        records: &'r [ExternalIdentityRecord],
        hashes: &RommLookupHashes,
        verified_platform: Option<&str>,
    ) -> RommHashMatch<'r> {
        if records.len() != self.record_count {
            return RommHashMatch::None;
        }
        let wanted = hashes.parsed();
        let mut candidates: Vec<usize> = wanted
            .iter()
            .filter_map(|hash| self.by_hash.get(&(hash.algorithm, hash.value.clone())))
            .flatten()
            .copied()
            .collect();
        candidates.sort_unstable();
        candidates.dedup();

        let mut hits: Vec<RommHashHit<'r>> = Vec::new();
        for position in candidates {
            let record = &records[position];
            let Some(agreed_on) = agreement(record, &wanted, hashes.size_bytes) else {
                continue;
            };
            // A multi-file RomM game publishes one record per file; it is
            // still one game.
            if hits
                .iter()
                .any(|hit| hit.record.provider_game_id == record.provider_game_id)
            {
                continue;
            }
            hits.push(RommHashHit {
                record,
                agreed_on,
                platform: platform_agreement(record, verified_platform),
            });
        }
        match hits.len() {
            0 => RommHashMatch::None,
            1 => RommHashMatch::One(hits.remove(0)),
            _ => RommHashMatch::Several(hits),
        }
    }
}

/// The strongest algorithm on which the record agrees with the game, or
/// `None` when any shared algorithm disagrees or only an unsized CRC32 agrees.
fn agreement(
    record: &ExternalIdentityRecord,
    wanted: &[ExternalHash],
    size_bytes: Option<u64>,
) -> Option<HashAlgorithm> {
    let mut strongest: Option<HashAlgorithm> = None;
    for hash in wanted {
        let Some(theirs) = record.hash(hash.algorithm) else {
            continue;
        };
        if theirs.value != hash.value {
            return None;
        }
        strongest = strongest.max(Some(hash.algorithm));
    }
    match strongest {
        Some(HashAlgorithm::Crc32) => {
            let sizes_agree = matches!(
                (size_bytes, record.file_size_bytes),
                (Some(ours), Some(theirs)) if ours == theirs
            );
            sizes_agree.then_some(HashAlgorithm::Crc32)
        }
        other => other,
    }
}

fn platform_agreement(
    record: &ExternalIdentityRecord,
    verified_platform: Option<&str>,
) -> RommPlatformAgreement {
    match (verified_platform, record.platform_candidate.as_deref()) {
        (Some(ours), Some(theirs)) if ours.eq_ignore_ascii_case(theirs) => {
            RommPlatformAgreement::Agrees
        }
        (Some(_), Some(theirs)) => RommPlatformAgreement::Differs {
            romm_platform: theirs.to_string(),
        },
        _ => RommPlatformAgreement::Unknown,
    }
}

#[cfg(test)]
#[path = "hash_match_tests.rs"]
mod tests;
