//! One read-only view of what is already known about a game's identity.
//!
//! EmuWiz keeps identity facts in existing stores: the live
//! [`GameIdentityReport`] of the last scan, the cached
//! [`crate::verified_identity_cache`] rows (`verified_identity_facts`), and the
//! saved DAT matches ([`LibraryDatIdentitySummary`], `library_dat_identities`).
//! Saves, cheats, naming, grouping and RomM each used to pick their own slice.
//! This module joins them under one freshness rule so every consumer reads the
//! same answer. It adds no store, writes nothing and inspects no file.
//!
//! # Never an authorization
//!
//! Like the cache it reads, the view is for display, matching and grouping
//! only. Launch, cheat Apply and every write keep re-inspecting the content
//! fresh; nothing here may be passed to them as proof.
//!
//! # Freshness rule
//!
//! * A live report from a scan that finished is current evidence and wins
//!   over the cache for every kind it reached a verdict on - a rejected value
//!   (Missing, Invalid, Ambiguous, Candidate) suppresses the cached fact just
//!   as a verified one replaces it. "Not checked" statuses (Deferred,
//!   Unsupported, ResourceLimitReached) leave the cache alone. A report an
//!   unfinished scan left behind is history and is ignored.
//! * A cached fact counts only when its file snapshot is
//!   [`IdentityFactFreshness::Current`]. `Stale` facts are dropped; `Unknown`
//!   ones are kept as [`ViewFreshness::NotRechecked`] and never returned as
//!   verified.
//! * A DAT match counts only when it is a single cryptographic match whose
//!   [`DatProvenanceFreshness`] is `Current` (which already folds in the
//!   source's `revision_marked_stale` mark).
//! * Two different verified values for one kind are a conflict: neither is
//!   returned as verified, and both are listed in [`GameIdentityView::conflicts`].
//!   Candidate, filename-only and other unverified evidence is never included.

use crate::dat::library_identity_summary::{DatProvenanceFreshness, LibraryDatIdentitySummary};
use crate::game_identity::{GameIdentityReport, IdentityConfidence, IdentityKind, IdentityStatus};
use crate::verified_identity_cache::{IdentityFactFreshness, PersistedIdentityFact};

/// Kinds that name one release (a disc or package serial, product code or
/// game id), read from the content itself. Shared so every consumer that
/// asks "which release is this" means the same thing.
pub const RELEASE_SERIAL_KINDS: &[IdentityKind] = &[
    IdentityKind::Ps1Serial,
    IdentityKind::Ps2Serial,
    IdentityKind::PspDiscId,
    IdentityKind::Ps3TitleId,
    IdentityKind::Ps4TitleId,
    IdentityKind::SaturnProductNumber,
    IdentityKind::DreamcastProductCode,
    IdentityKind::SegaCdProductCode,
    IdentityKind::DolphinGameId,
];

/// Kinds that tell revisions, discs or regions of one release apart, read
/// from the content itself. A serial alone is shared by every revision.
pub const RELEASE_QUALIFIER_KINDS: &[IdentityKind] = &[
    IdentityKind::DolphinRevision,
    IdentityKind::DolphinDiscNumber,
    IdentityKind::DolphinRegion,
    IdentityKind::Pcsx2ExecutableCrc,
];

/// Whether a fact in the view can be relied on now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewFreshness {
    /// From a finished scan, or a cached fact whose file has not changed.
    Current,
    /// Cached, but the file could not be compared with its snapshot.
    NotRechecked,
}

/// Where a fact came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewSource {
    LiveReport,
    Cached,
}

/// One verified identity fact (serial, product code, game id, content hash...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewFact {
    pub kind: IdentityKind,
    pub value: String,
    pub freshness: ViewFreshness,
    pub source: ViewSource,
}

/// One saved DAT match that still describes the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewDatMatch {
    pub source_id: String,
    pub canonical_name: Option<String>,
    pub rom_name: Option<String>,
    pub region: Option<String>,
    pub revision: Option<String>,
}

/// Two verified values that disagree for one kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewConflict {
    pub kind: IdentityKind,
    pub values: Vec<String>,
}

/// Everything already known about one game's identity, under one rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameIdentityView {
    pub facts: Vec<ViewFact>,
    pub dat_matches: Vec<ViewDatMatch>,
    pub conflicts: Vec<ViewConflict>,
}

impl GameIdentityView {
    /// Builds the view from facts the caller already has. Pure.
    ///
    /// `live_current` is `false` when the scan that produced `live` did not
    /// finish; its report is then ignored.
    pub fn build(
        live: Option<&GameIdentityReport>,
        live_current: bool,
        cached: &[(PersistedIdentityFact, IdentityFactFreshness)],
        dat: &[LibraryDatIdentitySummary],
    ) -> Self {
        let mut facts: Vec<ViewFact> = Vec::new();
        // Kinds the finished scan looked at and reached a verdict on, whether
        // it confirmed a value or rejected one. The cache never outranks them.
        let mut superseded: Vec<IdentityKind> = Vec::new();
        if let Some(report) = live.filter(|_| live_current) {
            for evidence in &report.evidence {
                if supersedes_cache(evidence.status) && !superseded.contains(&evidence.kind) {
                    superseded.push(evidence.kind);
                }
                if evidence.status != IdentityStatus::Verified
                    || evidence.confidence == IdentityConfidence::FilenameOnly
                {
                    continue;
                }
                let Some(value) = evidence.value.as_deref() else {
                    continue;
                };
                push_unique(
                    &mut facts,
                    ViewFact {
                        kind: evidence.kind,
                        value: value.to_owned(),
                        freshness: ViewFreshness::Current,
                        source: ViewSource::LiveReport,
                    },
                );
            }
        }
        for (fact, freshness) in cached {
            // A finished scan is newer evidence for every kind it reached a
            // verdict on, including a rejected value (Missing, Invalid,
            // Ambiguous, Candidate): the old cached value must not survive it.
            if superseded.contains(&fact.kind) {
                continue;
            }
            if fact.confidence == IdentityConfidence::FilenameOnly {
                continue;
            }
            let freshness = match freshness {
                IdentityFactFreshness::Current => ViewFreshness::Current,
                IdentityFactFreshness::Unknown => ViewFreshness::NotRechecked,
                IdentityFactFreshness::Stale => continue,
            };
            push_unique(
                &mut facts,
                ViewFact {
                    kind: fact.kind,
                    value: fact.value.clone(),
                    freshness,
                    source: ViewSource::Cached,
                },
            );
        }

        let mut conflicts: Vec<ViewConflict> = Vec::new();
        for fact in &facts {
            if conflicts.iter().any(|c| c.kind == fact.kind) {
                continue;
            }
            let mut values: Vec<String> = facts
                .iter()
                .filter(|f| f.kind == fact.kind)
                .map(|f| f.value.clone())
                .collect();
            values.sort();
            values.dedup();
            if values.len() > 1 {
                conflicts.push(ViewConflict {
                    kind: fact.kind,
                    values,
                });
            }
        }

        let dat_matches = dat
            .iter()
            .filter(|summary| {
                summary.is_verified()
                    && summary.provenance_freshness == DatProvenanceFreshness::Current
            })
            .map(|summary| ViewDatMatch {
                source_id: summary.source.source_id.clone(),
                canonical_name: summary.canonical.canonical_dat_name.clone(),
                rom_name: summary.canonical.canonical_rom_name.clone(),
                region: summary.canonical.region.clone(),
                revision: summary.canonical.revision.clone(),
            })
            .collect();

        Self {
            facts,
            dat_matches,
            conflicts,
        }
    }

    /// The current verified values of these kinds, without conflicting ones,
    /// in a stable order. `NotRechecked` facts are never returned.
    pub fn verified_values(&self, kinds: &[IdentityKind]) -> Vec<String> {
        let mut out: Vec<String> = self
            .facts
            .iter()
            .filter(|f| kinds.contains(&f.kind))
            .filter(|f| f.freshness == ViewFreshness::Current)
            .filter(|f| !self.conflicts.iter().any(|c| c.kind == f.kind))
            .map(|f| f.value.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The current, non-conflicting revision/disc/region qualifiers of this
    /// release, as stable `Kind=value` strings in a fixed order. Two files
    /// with the same serial are the same release only when these are equal.
    pub fn release_qualifiers(&self) -> Vec<String> {
        RELEASE_QUALIFIER_KINDS
            .iter()
            .flat_map(|kind| {
                self.verified_values(std::slice::from_ref(kind))
                    .into_iter()
                    .map(move |value| format!("{kind:?}={value}"))
            })
            .collect()
    }

    /// Reads the cached verified facts for one archive and builds the view.
    ///
    /// `current_file` is the file's identity now, used only to decide cached
    /// freshness (`None` keeps those facts `NotRechecked`). `dat` is the
    /// caller's saved DAT summaries: only the caller knows which sources are
    /// configured, their current revisions and the item's current hashes,
    /// which [`crate::database::Database::library_dat_identity_summary_for_item`]
    /// needs to judge DAT freshness honestly.
    pub fn load(
        database: &crate::database::Database,
        archive_id: i64,
        live: Option<&GameIdentityReport>,
        live_current: bool,
        current_file: Option<&crate::launch::process_spawn::CapturedFileIdentity>,
        dat: &[LibraryDatIdentitySummary],
    ) -> crate::Result<Self> {
        let cached = database
            .verified_identity_facts_for_archive_with_freshness(archive_id, current_file)?;
        Ok(Self::build(live, live_current, &cached, dat))
    }
}

/// Whether a finished scan's evidence of this status replaces the cache for
/// its kind. Statuses that mean "not checked" (Deferred, Unsupported,
/// ResourceLimitReached) leave the cached fact in place under its own
/// freshness rule.
fn supersedes_cache(status: IdentityStatus) -> bool {
    match status {
        IdentityStatus::Verified
        | IdentityStatus::Candidate
        | IdentityStatus::Missing
        | IdentityStatus::Invalid
        | IdentityStatus::Ambiguous => true,
        IdentityStatus::Deferred
        | IdentityStatus::Unsupported
        | IdentityStatus::ResourceLimitReached => false,
    }
}

fn push_unique(facts: &mut Vec<ViewFact>, fact: ViewFact) {
    if !facts
        .iter()
        .any(|f| f.kind == fact.kind && f.value == fact.value)
    {
        facts.push(fact);
    }
}

#[cfg(test)]
#[path = "game_identity_view_tests.rs"]
mod tests;
