//! What the metadata engine has stored for a game, read-only.
//!
//! The engine (`archivefs_core::metadata_engine`) keeps provider results,
//! the user's corrections and downloaded artwork in its own folder. This
//! reads them into the shared resolver's candidates. It never asks a
//! provider, downloads or writes anything.
use archivefs_core::metadata_aggregation::{AggregationInput, Provider};
use archivefs_core::metadata_engine::{
    assets::AssetCache,
    evidence::candidate_keys,
    policy::load_policy,
    store::{MetadataStore, add_candidates},
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub(super) struct EngineOverlay {
    store: MetadataStore,
    assets: AssetCache,
    /// Names of everything stored, so a game with nothing stored costs no
    /// disk access.
    names: HashSet<String>,
    /// The user's provider order (enabled providers, highest first).
    priority: Vec<Provider>,
}

impl EngineOverlay {
    /// `None` when the engine has stored nothing yet.
    pub(super) fn open() -> Option<Self> {
        Self::open_at(&archivefs_core::metadata_engine::default_engine_root().ok()?)
    }

    pub(super) fn open_at(root: &Path) -> Option<Self> {
        let store = MetadataStore::new(root);
        let names = store.stored_names();
        (!names.is_empty()).then(|| Self {
            store,
            assets: AssetCache::new(root),
            names,
            // An unreadable policy falls back to the default order.
            priority: load_policy(root).unwrap_or_default().enabled_order(),
        })
    }

    pub(super) fn priority(&self) -> &[Provider] {
        &self.priority
    }

    /// The candidates stored for one game, or `None` when there are none.
    /// `sha1` is the game's content hash when the library knows it, so a
    /// renamed or moved game keeps its metadata.
    pub(super) fn candidates(&self, sha1: Option<&str>, path: &Path) -> Option<AggregationInput> {
        if !candidate_keys(sha1, path)
            .iter()
            .any(|key| self.names.contains(key.as_str()))
        {
            return None;
        }
        let record = self.store.find(sha1, path).ok().flatten()?;
        let mut input = AggregationInput::default();
        add_candidates(&record, &self.assets, &mut input);
        (!input.metadata.is_empty() || !input.artwork.is_empty()).then_some(input)
    }

    /// The local picture behind an artwork candidate from [`Self::candidates`].
    pub(super) fn picture(
        candidate: &archivefs_core::metadata_aggregation::ArtworkCandidate,
    ) -> PathBuf {
        candidate.path.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::metadata_aggregation::{MetadataField, SourceClass};
    use archivefs_core::metadata_engine::evidence::GameKey;
    use archivefs_core::metadata_engine::store::GameRecord;

    #[test]
    fn nothing_stored_means_no_overlay_and_a_correction_is_offered_as_an_override() {
        let root = tempfile::tempdir().unwrap();
        assert!(EngineOverlay::open_at(root.path()).is_none());

        let game = Path::new("/library/snes/game.sfc");
        let store = MetadataStore::new(root.path());
        let mut record = GameRecord::new(GameKey::from_path(game));
        record.set_manual_field(MetadataField::Developer, "My Studio", 5);
        store.save(&record).unwrap();

        let overlay = EngineOverlay::open_at(root.path()).unwrap();
        assert!(
            overlay
                .candidates(None, Path::new("/library/snes/other.sfc"))
                .is_none()
        );
        let input = overlay.candidates(None, game).unwrap();
        assert_eq!(input.metadata.len(), 1);
        assert_eq!(input.metadata[0].value, "My Studio");
        assert_eq!(input.metadata[0].provenance.provider, Provider::Manual);
        assert_eq!(
            input.metadata[0].provenance.source_class,
            SourceClass::LocalOverride
        );
    }
}
