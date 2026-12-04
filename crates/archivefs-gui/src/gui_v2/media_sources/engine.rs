//! What the metadata engine has stored for a game, read-only.
//!
//! The engine (`archivefs_core::metadata_engine`) keeps provider results,
//! the user's corrections and downloaded artwork in its own folder. This
//! reads them into the shared resolver's candidates. It never asks a
//! provider, downloads or writes anything.
//!
//! Engine results never change what a game already showed:
//! - they are added after every existing source, so the catalogue, ES-DE,
//!   LaunchBox, RomM and ScreenScraper keep the precedence they had;
//! - a provider record never supplies a title, platform or region;
//! - only the user's own corrections outrank the existing sources;
//! - the user's provider order is applied only once they have saved one,
//!   and then only among the providers it names.
use super::Source;
use archivefs_core::metadata_aggregation::{
    self, AggregationInput, ArtworkCandidate, MetadataCandidate, Provider, ProviderStatus,
    ResolvedMetadata,
};
use archivefs_core::metadata_engine::{
    assets::AssetCache,
    evidence::candidate_keys,
    policy::{ProviderPolicy, load_policy, policy_path},
    store::{MetadataStore, add_candidates},
};
use std::{collections::HashSet, path::Path};

pub(super) struct EngineOverlay {
    store: MetadataStore,
    assets: AssetCache,
    /// Names of everything stored, so a game with nothing stored costs no
    /// disk access.
    names: HashSet<String>,
    policy: ProviderPolicy,
    /// The user's provider order (enabled providers, highest first), when
    /// they have saved one.
    priority: Option<Vec<Provider>>,
}

impl EngineOverlay {
    /// `None` when the engine has stored nothing yet.
    pub(super) fn open() -> Option<Self> {
        Self::open_at(&archivefs_core::metadata_engine::default_engine_root().ok()?)
    }

    pub(super) fn open_at(root: &Path) -> Option<Self> {
        let store = MetadataStore::new(root);
        let names = store.stored_names();
        if names.is_empty() {
            return None;
        }
        // An unreadable policy falls back to the default order.
        let policy = load_policy(root).unwrap_or_default();
        let priority = policy_path(root).is_file().then(|| policy.enabled_order());
        Some(Self {
            store,
            assets: AssetCache::new(root),
            names,
            policy,
            priority,
        })
    }

    /// The order to rank configurable providers by, or `None` when the user
    /// has not saved one (nothing is re-ranked then).
    pub(super) fn priority(&self) -> Option<&[Provider]> {
        self.priority.as_deref()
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
        add_candidates(&record, &self.assets, &self.policy, &mut input);
        (!input.metadata.is_empty() || !input.artwork.is_empty()).then_some(input)
    }
}

/// Adds a game's engine candidates after everything already collected.
pub(super) fn append(
    engine: Option<AggregationInput>,
    metadata: &mut Vec<MetadataCandidate>,
    artwork: &mut Vec<(ArtworkCandidate, Source)>,
    status: &mut Vec<ProviderStatus>,
) {
    let Some(engine) = engine else {
        return;
    };
    metadata.extend(engine.metadata);
    artwork.extend(engine.artwork.into_iter().map(|candidate| {
        let picture = candidate.path.clone();
        (candidate, Source::Local(picture))
    }));
    status.extend(engine.provider_status);
}

/// Resolves one game's candidates, ranking configurable providers by the
/// user's saved order when there is one.
pub(super) fn resolve(input: AggregationInput, priority: Option<&[Provider]>) -> ResolvedMetadata {
    match priority {
        Some(priority) => metadata_aggregation::resolve_with_priority(input, priority),
        None => metadata_aggregation::resolve(input),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::metadata_aggregation::{AssetKind, MetadataField, Provenance, SourceClass};
    use archivefs_core::metadata_engine::evidence::{GameKey, MatchBasis};
    use archivefs_core::metadata_engine::policy::save_policy;
    use archivefs_core::metadata_engine::store::{GameRecord, ProviderRecord, RecordState};
    use std::path::PathBuf;

    const GAME: &str = "/library/snes/game.sfc";

    fn provenance(provider: Provider, class: SourceClass) -> Provenance {
        Provenance {
            provider,
            source_class: class,
            retrieved_at_unix_seconds: 0,
            detail: "fixture".into(),
            cache_path: None,
        }
    }

    fn field(provider: Provider, field: MetadataField, value: &str) -> MetadataCandidate {
        MetadataCandidate {
            field,
            value: value.into(),
            // The class the media index gives its own sources.
            provenance: provenance(provider, SourceClass::ProviderCache),
        }
    }

    fn cover(provider: Provider, class: SourceClass, name: &str) -> (ArtworkCandidate, Source) {
        let path = PathBuf::from(name);
        (
            ArtworkCandidate {
                kind: AssetKind::CoverFront,
                path: path.clone(),
                cached: true,
                provenance: provenance(provider, class),
            },
            Source::Local(path),
        )
    }

    /// What the media index collects for a game today, in its own order:
    /// catalogue title and platform, ES-DE, then RomM, then ScreenScraper.
    fn existing() -> (Vec<MetadataCandidate>, Vec<(ArtworkCandidate, Source)>) {
        (
            vec![
                field(
                    Provider::Local,
                    MetadataField::Title,
                    "Catalogue Title (USA)",
                ),
                field(Provider::Local, MetadataField::Platform, "SNES"),
                field(Provider::EsDe, MetadataField::Description, "es-de text"),
                field(Provider::Romm, MetadataField::Description, "romm text"),
                field(Provider::Romm, MetadataField::Genre, "romm genre"),
                field(
                    Provider::ScreenScraper,
                    MetadataField::Description,
                    "screenscraper text",
                ),
                field(
                    Provider::ScreenScraper,
                    MetadataField::Genre,
                    "screenscraper genre",
                ),
            ],
            vec![
                cover(Provider::EsDe, SourceClass::LocalEvidence, "esde-cover.png"),
                cover(Provider::Romm, SourceClass::ProviderCache, "romm-cover.png"),
            ],
        )
    }

    /// Resolves the game the way the media index does, with the overlay.
    fn resolved_with(overlay: Option<&EngineOverlay>) -> ResolvedMetadata {
        let (mut metadata, mut artwork) = existing();
        let mut status = Vec::new();
        let engine = overlay.and_then(|overlay| overlay.candidates(None, Path::new(GAME)));
        let priority = engine
            .as_ref()
            .and(overlay)
            .and_then(|overlay| overlay.priority());
        append(engine, &mut metadata, &mut artwork, &mut status);
        resolve(
            AggregationInput {
                metadata,
                artwork: artwork
                    .into_iter()
                    .map(|(candidate, _)| candidate)
                    .collect(),
                provider_status: status,
            },
            priority,
        )
    }

    fn provider_record(fields: &[(MetadataField, &str)]) -> ProviderRecord {
        ProviderRecord {
            provider_game_id: Some("1".to_string()),
            title: Some("Provider Title".to_string()),
            fetched_at_unix_seconds: 1,
            basis: MatchBasis::Hash,
            state: RecordState::Accepted,
            fields: fields
                .iter()
                .map(|(field, value)| (*field, value.to_string()))
                .collect(),
            assets: Vec::new(),
        }
    }

    fn assert_unchanged(now: &ResolvedMetadata, before: &ResolvedMetadata) {
        for field in [
            MetadataField::Title,
            MetadataField::Platform,
            MetadataField::Description,
            MetadataField::Genre,
        ] {
            assert_eq!(
                now.fields[&field].value, before.fields[&field].value,
                "{field:?}"
            );
            assert_eq!(
                now.fields[&field].provenance.provider, before.fields[&field].provenance.provider,
                "{field:?}"
            );
        }
        assert_eq!(
            now.artwork[&AssetKind::CoverFront].path,
            before.artwork[&AssetKind::CoverFront].path
        );
    }

    #[test]
    fn nothing_stored_means_no_overlay() {
        let root = tempfile::tempdir().unwrap();
        assert!(EngineOverlay::open_at(root.path()).is_none());
    }

    #[test]
    fn one_correction_changes_only_its_own_field() {
        let root = tempfile::tempdir().unwrap();
        let before = resolved_with(None);
        assert_eq!(
            before.fields[&MetadataField::Title].value,
            "Catalogue Title (USA)"
        );
        assert_eq!(
            before.fields[&MetadataField::Description].value,
            "es-de text"
        );
        assert_eq!(before.fields[&MetadataField::Genre].value, "romm genre");

        let store = MetadataStore::new(root.path());
        let mut record = GameRecord::new(GameKey::from_path(Path::new(GAME)));
        record.set_manual_field(MetadataField::Developer, "My Studio", 5);
        store.save(&record).unwrap();

        let overlay = EngineOverlay::open_at(root.path()).unwrap();
        assert!(
            overlay
                .candidates(None, Path::new("/library/snes/other.sfc"))
                .is_none()
        );
        assert!(overlay.priority().is_none(), "no order was saved");
        let now = resolved_with(Some(&overlay));
        assert_unchanged(&now, &before);
        let developer = &now.fields[&MetadataField::Developer];
        assert_eq!(developer.value, "My Studio");
        assert_eq!(developer.provenance.provider, Provider::Manual);
        assert_eq!(
            developer.provenance.source_class,
            SourceClass::LocalOverride
        );
    }

    #[test]
    fn provider_records_fill_gaps_and_never_replace_the_title_or_an_existing_source() {
        let root = tempfile::tempdir().unwrap();
        let before = resolved_with(None);
        let store = MetadataStore::new(root.path());
        let mut record = GameRecord::new(GameKey::from_path(Path::new(GAME)));
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(&[
                (MetadataField::Title, "Provider Title"),
                (MetadataField::Platform, "Super Famicom"),
                (MetadataField::Region, "Japan"),
                (MetadataField::Description, "tgdb text"),
                (MetadataField::Genre, "tgdb genre"),
                (MetadataField::Publisher, "tgdb publisher"),
            ]),
        );
        store.save(&record).unwrap();

        // No saved order: nothing that showed before changes.
        let overlay = EngineOverlay::open_at(root.path()).unwrap();
        let now = resolved_with(Some(&overlay));
        assert_unchanged(&now, &before);
        assert_eq!(
            now.fields[&MetadataField::Publisher].value,
            "tgdb publisher"
        );
        assert!(!now.fields.contains_key(&MetadataField::Region));

        // A saved order ranks the providers it names (TheGamesDB over RomM
        // for the genre). The catalogue title and platform, the ES-DE
        // description and the local ES-DE cover stay.
        let mut policy = ProviderPolicy::default();
        policy
            .set_order_from_slugs(&["thegamesdb", "romm"])
            .unwrap();
        save_policy(root.path(), &policy).unwrap();
        let overlay = EngineOverlay::open_at(root.path()).unwrap();
        let ordered = resolved_with(Some(&overlay));
        assert_eq!(
            ordered.fields[&MetadataField::Title].value,
            "Catalogue Title (USA)"
        );
        assert_eq!(
            ordered.fields[&MetadataField::Title].provenance.provider,
            Provider::Local
        );
        assert_eq!(ordered.fields[&MetadataField::Platform].value, "SNES");
        assert_eq!(
            ordered.fields[&MetadataField::Description].value,
            "es-de text"
        );
        assert_eq!(ordered.fields[&MetadataField::Genre].value, "tgdb genre");
        assert_eq!(
            ordered.artwork[&AssetKind::CoverFront].path,
            PathBuf::from("esde-cover.png")
        );

        // A disabled provider's stored record contributes nothing.
        policy.disabled.insert(Provider::TheGamesDb);
        save_policy(root.path(), &policy).unwrap();
        let overlay = EngineOverlay::open_at(root.path()).unwrap();
        assert!(overlay.candidates(None, Path::new(GAME)).is_none());
    }
}
