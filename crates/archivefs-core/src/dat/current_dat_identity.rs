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
