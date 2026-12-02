//! The RomM game for a library file whose path RomM does not know, found by
//! the content EmuWiz has verified.
//!
//! Path linkage is tried first by every caller. This is the fallback for a
//! game RomM stores somewhere else (another folder, another name, another
//! machine): the game's current verified DAT match supplies the hashes of the
//! ROM itself ([`crate::game_identity_view::GameIdentityView::lookup_hashes`]),
//! and [`super::hash_match`] finds the RomM records holding that content.
//!
//! Only a game with a verified DAT match is looked up. When several RomM
//! games hold the same content, one is used only if they agree on the game
//! and are filed under the game's own platform
//! ([`RommHashMatch::preferred`]); otherwise none is. A record filed under
//! another platform is never used. A match is
//! display enrichment only: it never verifies a game, never changes a
//! platform and is never passed to a write as proof.
//!
//! Read-only throughout: the library database is opened read-only, nothing
//! is written to RomM or EmuWiz, and nothing here contacts RomM.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::dat::configured_catalogues::{ConfiguredCatalogue, load_configured_catalogues_among};
use crate::dat::library_identity_summary::DatVerificationState;
use crate::database::{ArchivePathLookup, Database};
use crate::game_identity_view::GameIdentityView;
use crate::identity_source::model::ExternalIdentityRecord;

use super::hash_match::{RommHashKeys, RommHashMatch, RommLookupHashes, RommPreferredRecord};

/// What the fallback found for one library file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RommContentLookup<'a> {
    /// The library database has no game at this path.
    NotInLibrary,
    /// The game has no current verified DAT match to look up by.
    NotVerified,
    /// The game was looked up by its verified content.
    Searched(RommHashMatch<'a>),
}

impl<'a> RommContentLookup<'a> {
    /// What a display may use, duplicates taken into account
    /// ([`RommHashMatch::preferred`]).
    pub fn preferred(&self) -> RommPreferredRecord<'a> {
        match self {
            Self::Searched(found) => found.preferred(),
            Self::NotInLibrary | Self::NotVerified => RommPreferredRecord::None,
        }
    }

    /// The record to show, and how many agreeing RomM games it was chosen
    /// among (1 when there was only one).
    pub fn record_to_show(&self) -> Option<(&'a ExternalIdentityRecord, usize)> {
        match self.preferred() {
            RommPreferredRecord::Use { hit, among } => Some((hit.record, among)),
            _ => None,
        }
    }
}

/// Finds RomM records by verified content for library files, holding what it
/// needs between lookups: the records, their hash keys, the read-only
/// library database and the DAT catalogues loaded so far.
pub struct RommVerifiedContent {
    records: Vec<ExternalIdentityRecord>,
    keys: RommHashKeys,
    database: Database,
    paths: ArchivePathLookup,
    dat_sources_config: Option<PathBuf>,
    catalogues: HashMap<String, ConfiguredCatalogue>,
    catalogues_read: HashSet<String>,
    /// The database's `data_version` when `paths` and the catalogues were
    /// read.
    data_version: i64,
    /// Counts the times the library changed under this matcher.
    revision: u64,
}

impl RommVerifiedContent {
    /// Opens the library database read-only and indexes `records` by hash.
    /// Records without any hash can never match and are not kept.
    pub fn open(
        database_path: &Path,
        dat_sources_config: Option<PathBuf>,
        records: impl IntoIterator<Item = ExternalIdentityRecord>,
    ) -> crate::Result<Self> {
        let database = Database::open_read_only(database_path)?;
        Self::with_database(database, dat_sources_config, records)
    }

    /// As [`Self::open`], for a database the caller already opened.
    pub fn with_database(
        database: Database,
        dat_sources_config: Option<PathBuf>,
        records: impl IntoIterator<Item = ExternalIdentityRecord>,
    ) -> crate::Result<Self> {
        let records: Vec<ExternalIdentityRecord> = records
            .into_iter()
            .filter(|record| !record.hashes.is_empty())
            .collect();
        let keys = RommHashKeys::of(&records);
        let paths = database.archive_path_lookup()?;
        let data_version = database.data_version()?;
        Ok(Self {
            records,
            keys,
            database,
            paths,
            dat_sources_config,
            catalogues: HashMap::new(),
            catalogues_read: HashSet::new(),
            data_version,
            revision: 0,
        })
    }

    /// Notices a library changed since the last call (a game verified,
    /// rescanned, added or removed) and rereads what was read from it. The
    /// number returned changes exactly when that happened, so a holder of
    /// earlier answers knows to forget them.
    pub fn revision(&mut self) -> crate::Result<u64> {
        let now = self.database.data_version()?;
        if now != self.data_version {
            self.paths = self.database.archive_path_lookup()?;
            // A changed library often comes with changed catalogues.
            self.catalogues.clear();
            self.catalogues_read.clear();
            self.data_version = now;
            self.revision = self.revision.wrapping_add(1);
        }
        Ok(self.revision)
    }

    /// Looks one library file up by its verified content.
    ///
    /// Reads the file's metadata (the shared freshness rule), never its
    /// contents, and only for a game with a verified DAT match.
    pub fn find(&mut self, local_path: &Path) -> crate::Result<RommContentLookup<'_>> {
        self.revision()?;
        let Some(archive_id) = self.paths.find(local_path)? else {
            return Ok(RommContentLookup::NotInLibrary);
        };
        let Some(archive) = self.database.load_archive(archive_id)? else {
            return Ok(RommContentLookup::NotInLibrary);
        };
        let verified_sources: HashSet<String> = self
            .database
            .library_dat_identities_for_item(archive.id)?
            .into_iter()
            .filter(|row| {
                matches!(
                    row.verification_state,
                    DatVerificationState::VerifiedSingleMatch { .. }
                )
            })
            .map(|row| row.source.source_id)
            .collect();
        if verified_sources.is_empty() {
            return Ok(RommContentLookup::NotVerified);
        }
        self.read_catalogues(&verified_sources);

        let view = GameIdentityView::load_with_lookup(&self.database, &archive, &self.catalogues)?;
        let Some(lookup) = view.lookup_hashes() else {
            return Ok(RommContentLookup::NotVerified);
        };
        Ok(RommContentLookup::Searched(self.keys.find(
            &self.records,
            &RommLookupHashes::from_lookup(lookup),
            archive.platform.as_deref(),
        )))
    }

    /// Reads the catalogues not read before, once each. A catalogue that is
    /// missing or disabled is simply absent, as everywhere else, so a game
    /// verified only against it has no current match.
    fn read_catalogues(&mut self, wanted: &HashSet<String>) {
        let unread: HashSet<String> = wanted.difference(&self.catalogues_read).cloned().collect();
        if unread.is_empty() {
            return;
        }
        if let Some(config) = &self.dat_sources_config {
            self.catalogues
                .extend(load_configured_catalogues_among(config, Some(&unread)));
        }
        self.catalogues_read.extend(unread);
    }
}

#[cfg(test)]
#[path = "verified_content_tests.rs"]
mod tests;
