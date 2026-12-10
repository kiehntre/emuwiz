//! One rule for "is this saved DAT match still current", shared by Blue's
//! library load and by every non-GUI reader (CLI, background reports).
//!
//! Moved, unchanged, out of `archivefs-gui`'s `database_load`: for each saved
//! `library_dat_identities` row of an archive it checks the outer file
//! against the audit's proof, uses the configured source's current revision,
//! marks a changed or missing file `Stale`, and applies the configured
//! catalogue's own saved-identity check. Read-only: it reads the database
//! and stats the file, and writes nothing.

use std::collections::HashMap;
use std::path::Path;

use super::configured_catalogues::ConfiguredCatalogue;
use super::library_identity_summary::{
    DatProvenanceFreshness, DiscFileState, LibraryDatIdentitySummary, PersistedLibraryDatIdentity,
};
use crate::database::Database;

/// One saved DAT row of an archive, judged against the file and source now.
#[derive(Debug, Clone)]
pub struct CurrentDatIdentity {
    /// The saved row as stored.
    pub persisted: PersistedLibraryDatIdentity,
    /// How the outer file compares with the one the audit hashed.
    pub file_state: DiscFileState,
    /// Whether the row's source is configured now.
    pub source_configured: bool,
    /// The row's summary with freshness decided, or `None` when the database
    /// has no summary for it.
    pub summary: Option<LibraryDatIdentitySummary>,
}

/// Every saved DAT row of one archive, with its freshness decided by the one
/// shared rule. `absolute_path` is the archive's path now.
pub fn current_dat_identities(
    database: &Database,
    archive_id: i64,
    absolute_path: &Path,
    configured_sources: &HashMap<String, ConfiguredCatalogue>,
) -> crate::Result<Vec<CurrentDatIdentity>> {
    let mut out = Vec::new();
    for persisted in database.library_dat_identities_for_item(archive_id)? {
        let file_state = persisted.file_state_for_path(absolute_path);
        let current_hashes =
            (file_state == DiscFileState::Unchanged).then(|| persisted.audited_hashes.clone());
        let configured_source = configured_sources.get(&persisted.source.source_id);
        let current_source_revision =
            configured_source.and_then(|source| source.revision.as_deref());
        let mut summary = database.library_dat_identity_summary_for_item(
            archive_id,
            &persisted.source.source_id,
            current_hashes.as_ref(),
            current_source_revision,
            configured_source.is_some(),
        )?;
        if let Some(summary) = summary.as_mut() {
            if matches!(
                file_state,
                DiscFileState::Changed(_) | DiscFileState::Missing(_)
            ) {
                summary.provenance_freshness = DatProvenanceFreshness::Stale;
            }
            if let Some(source) = configured_source {
                source.check_saved_identity(summary);
            }
        }
        out.push(CurrentDatIdentity {
            persisted,
            file_state,
            source_configured: configured_source.is_some(),
            summary,
        });
    }
    Ok(out)
}

/// How sure a catalogue name is for one library item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateNameFreshness {
    /// The file still matches the audit exactly, and the catalogue is the
    /// one that matched.
    Current,
}

/// One catalogue's name for a library item, for Rename to offer as a
/// candidate. Only a verified single match whose file is unchanged and whose
/// catalogue is still configured ever becomes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateName {
    /// The catalogue entry's own game name.
    pub name: String,
    /// The catalogue that said so, as the person knows it.
    pub source_label: String,
    pub freshness: CandidateNameFreshness,
}

/// The catalogue names of many library items in one pass: `items` pairs each
/// archive id with its path now. An item with no verified, current match is
/// simply absent: that is an empty slot, never a guess. Several catalogues
/// for one item give several separate candidates, in a stable order.
pub fn current_dat_names_for_items(
    database: &Database,
    items: &[(i64, std::path::PathBuf)],
    configured_sources: &HashMap<String, ConfiguredCatalogue>,
) -> crate::Result<HashMap<i64, Vec<CandidateName>>> {
    let mut out: HashMap<i64, Vec<CandidateName>> = HashMap::new();
    for (archive_id, path) in items {
        let mut names: Vec<CandidateName> = Vec::new();
        for identity in current_dat_identities(database, *archive_id, path, configured_sources)? {
            let Some(summary) = identity.summary.as_ref() else {
                continue;
            };
            if identity.file_state != DiscFileState::Unchanged
                || !identity.source_configured
                || !summary.is_verified()
                || summary.provenance_freshness != DatProvenanceFreshness::Current
            {
                continue;
            }
            let Some(name) = summary.canonical.canonical_dat_name.clone() else {
                continue;
            };
            let candidate = CandidateName {
                name,
                source_label: summary.source.source_name.clone(),
                freshness: CandidateNameFreshness::Current,
            };
            if !names.contains(&candidate) {
                names.push(candidate);
            }
        }
        if !names.is_empty() {
            names.sort_by(|a, b| {
                a.source_label
                    .cmp(&b.source_label)
                    .then_with(|| a.name.cmp(&b.name))
            });
            out.insert(*archive_id, names);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod candidate_name_tests {
    use super::*;

    #[test]
    fn an_item_with_no_saved_match_has_no_candidate_name() {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open_or_create(dir.path().join("library.db")).unwrap();
        let names = current_dat_names_for_items(
            &database,
            &[
                (1, dir.path().join("Game.zip")),
                (2, dir.path().join("B.zip")),
            ],
            &HashMap::new(),
        )
        .unwrap();
        // An empty slot, never a guess: Rename must work without it.
        assert!(names.is_empty());
    }
}
