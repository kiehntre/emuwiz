//! Per-game provider results, suggestions and the user's corrections.
//!
//! One JSON file per game under `<engine root>/games/`. Each provider's
//! answer is kept separately with where it came from, when, and how it was
//! matched; nothing is merged on disk. What a screen shows is computed from
//! these records by [`resolve_game`], so changing the provider priority
//! changes the result without fetching anything again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::assets::AssetCache;
use super::evidence::{GameKey, MatchBasis, VerifiedName, title_key};
use super::policy::ProviderPolicy;
use super::provider::AssetReference;
use crate::metadata_aggregation::{
    AggregationInput, ArtworkCandidate, AssetKind, MetadataCandidate, MetadataField, Provenance,
    Provider, ProviderStatus, ResolvedMetadata, SourceClass, resolve_with_priority,
};

pub const GAMES_DIRECTORY_NAME: &str = "games";
pub const RECORD_FORMAT_VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;
/// Fields a provider may never supply over a verified catalogue identity.
pub const IDENTITY_FIELDS: [MetadataField; 3] = [
    MetadataField::Title,
    MetadataField::Platform,
    MetadataField::Region,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum RecordState {
    /// Matched by proven evidence; used.
    Accepted,
    /// Not proven; shown for review, not used.
    Suggested { reason: String },
    /// A suggestion the user confirmed; used, and kept across refreshes.
    Confirmed { at_unix_seconds: u64 },
    /// A suggestion the user dismissed; never used and not offered again.
    Dismissed { at_unix_seconds: u64 },
}

impl RecordState {
    pub fn is_used(&self) -> bool {
        matches!(self, Self::Accepted | Self::Confirmed { .. })
    }
}

/// One provider's answer for one game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRecord {
    pub provider_game_id: Option<String>,
    /// The provider's own title, kept for comparison and review. It is only
    /// ever shown as the game's title when nothing stronger names the game.
    pub title: Option<String>,
    pub fetched_at_unix_seconds: u64,
    pub basis: MatchBasis,
    #[serde(flatten)]
    pub state: RecordState,
    #[serde(default)]
    pub fields: BTreeMap<MetadataField, String>,
    #[serde(default)]
    pub assets: Vec<AssetReference>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualField {
    pub value: String,
    pub set_at_unix_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualAsset {
    /// A picture or document the user chose. Read in place, never copied,
    /// moved or changed.
    pub path: PathBuf,
    pub set_at_unix_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameRecord {
    pub format_version: u32,
    pub key: GameKey,
    #[serde(default)]
    pub providers: BTreeMap<Provider, ProviderRecord>,
    /// When each provider last answered "not found".
    #[serde(default)]
    pub not_found: BTreeMap<Provider, u64>,
    /// Other providers' ids for this game, learned from a hash lookup.
    #[serde(default)]
    pub provider_ids: BTreeMap<Provider, String>,
    #[serde(default)]
    pub manual_fields: BTreeMap<MetadataField, ManualField>,
    #[serde(default)]
    pub manual_assets: BTreeMap<AssetKind, ManualAsset>,
}

impl GameRecord {
    pub fn new(key: GameKey) -> Self {
        Self {
            format_version: RECORD_FORMAT_VERSION,
            key,
            providers: BTreeMap::new(),
            not_found: BTreeMap::new(),
            provider_ids: BTreeMap::new(),
            manual_fields: BTreeMap::new(),
            manual_assets: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
            && self.not_found.is_empty()
            && self.provider_ids.is_empty()
            && self.manual_fields.is_empty()
            && self.manual_assets.is_empty()
    }

    /// Stores a provider's new answer without weakening what is there:
    /// - a confirmed record is only replaced by an accepted one;
    /// - a dismissed suggestion for the same provider game stays dismissed;
    /// - a used record is never replaced by a mere suggestion.
    ///
    /// Returns whether the new answer was stored.
    pub fn put_provider_record(&mut self, provider: Provider, record: ProviderRecord) -> bool {
        if let Some(current) = self.providers.get(&provider) {
            let incoming_is_suggestion = matches!(record.state, RecordState::Suggested { .. });
            let keep_current = match &current.state {
                RecordState::Confirmed { .. } | RecordState::Accepted => incoming_is_suggestion,
                RecordState::Dismissed { .. } => {
                    incoming_is_suggestion && current.provider_game_id == record.provider_game_id
                }
                RecordState::Suggested { .. } => false,
            };
            if keep_current {
                return false;
            }
        }
        self.not_found.remove(&provider);
        self.providers.insert(provider, record);
        true
    }

    /// Records "not found", unless a used or reviewed record exists: a
    /// provider outage or a changed search must not erase what was accepted.
    pub fn mark_not_found(&mut self, provider: Provider, now_unix_seconds: u64) {
        if self
            .providers
            .get(&provider)
            .is_some_and(|record| !matches!(record.state, RecordState::Suggested { .. }))
        {
            return;
        }
        self.providers.remove(&provider);
        self.not_found.insert(provider, now_unix_seconds);
    }

    pub fn set_manual_field(&mut self, field: MetadataField, value: &str, now_unix_seconds: u64) {
        self.manual_fields.insert(
            field,
            ManualField {
                value: value.trim().to_string(),
                set_at_unix_seconds: now_unix_seconds,
            },
        );
    }

    pub fn clear_manual_field(&mut self, field: MetadataField) -> bool {
        self.manual_fields.remove(&field).is_some()
    }

    pub fn set_manual_asset(&mut self, kind: AssetKind, path: &Path, now_unix_seconds: u64) {
        self.manual_assets.insert(
            kind,
            ManualAsset {
                path: path.to_path_buf(),
                set_at_unix_seconds: now_unix_seconds,
            },
        );
    }

    pub fn clear_manual_asset(&mut self, kind: AssetKind) -> bool {
        self.manual_assets.remove(&kind).is_some()
    }

    /// Confirms a suggestion so its fields and artwork are used.
    pub fn confirm(&mut self, provider: Provider, now_unix_seconds: u64) -> Result<(), String> {
        let record = self
            .providers
            .get_mut(&provider)
            .ok_or_else(|| format!("there is no {} result for this game", provider.label()))?;
        match record.state {
            RecordState::Suggested { .. } | RecordState::Dismissed { .. } => {
                record.state = RecordState::Confirmed {
                    at_unix_seconds: now_unix_seconds,
                };
                Ok(())
            }
            RecordState::Accepted | RecordState::Confirmed { .. } => Ok(()),
        }
    }

    /// Dismisses a suggestion (or a result the user disagrees with) so it is
    /// not used and not offered again.
    pub fn dismiss(&mut self, provider: Provider, now_unix_seconds: u64) -> Result<(), String> {
        let record = self
            .providers
            .get_mut(&provider)
            .ok_or_else(|| format!("there is no {} result for this game", provider.label()))?;
        record.state = RecordState::Dismissed {
            at_unix_seconds: now_unix_seconds,
        };
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct MetadataStore {
    root: PathBuf,
}

impl MetadataStore {
    pub fn new(engine_root: &Path) -> Self {
        Self {
            root: engine_root.join(GAMES_DIRECTORY_NAME),
        }
    }

    pub fn record_path(&self, key: &GameKey) -> PathBuf {
        let name = key.as_str();
        // `sha1-ab...` / `path-ab...`: shard on the first two hex digits.
        let shard = &name[5..7];
        self.root.join(shard).join(format!("{name}.json"))
    }

    /// The stored record, or an empty one when the game has none yet.
    pub fn load(&self, key: &GameKey) -> Result<GameRecord, String> {
        let Some(record) =
            super::read_json::<GameRecord>(&self.record_path(key), MAX_RECORD_BYTES)?
        else {
            return Ok(GameRecord::new(key.clone()));
        };
        if record.format_version != RECORD_FORMAT_VERSION {
            return Err(format!(
                "{} was written by a different EmuWiz version (format {})",
                self.record_path(key).display(),
                record.format_version
            ));
        }
        if record.key != *key {
            return Err(format!(
                "{} holds a record for a different game",
                self.record_path(key).display()
            ));
        }
        Ok(record)
    }

    pub fn save(&self, record: &GameRecord) -> Result<(), String> {
        super::write_json(&self.record_path(&record.key), record)
    }

    fn alias_path(&self, path: &Path) -> PathBuf {
        self.record_path(&GameKey::from_path(path))
            .with_extension("alias")
    }

    /// Notes that the game at `path` is stored under `key`, so a reader that
    /// knows only the path (and not the content hash) still finds the
    /// record. Nothing is written when the record is keyed by that path.
    pub fn link_path(&self, path: &Path, key: &GameKey) -> Result<(), String> {
        if *key == GameKey::from_path(path) {
            return Ok(());
        }
        let alias = self.alias_path(path);
        if std::fs::read_to_string(&alias).is_ok_and(|current| current.trim() == key.as_str()) {
            return Ok(());
        }
        if let Some(parent) = alias.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        }
        crate::atomic_write_text(&alias, key.as_str())
            .map_err(|error| format!("could not write {}: {error}", alias.display()))
    }

    /// The stored record for a game known by its content hash and/or its
    /// path: by hash, then by path, then through a path note left by
    /// [`Self::link_path`]. `None` when the game has no record.
    pub fn find(&self, sha1: Option<&str>, path: &Path) -> Result<Option<GameRecord>, String> {
        for key in super::evidence::candidate_keys(sha1, path) {
            if self.record_path(&key).is_file() {
                return self.load(&key).map(Some);
            }
        }
        let Some(key) = std::fs::read_to_string(self.alias_path(path))
            .ok()
            .and_then(|text| GameKey::parse(text.trim()))
        else {
            return Ok(None);
        };
        if self.record_path(&key).is_file() {
            self.load(&key).map(Some)
        } else {
            Ok(None)
        }
    }

    /// The names (record keys and path notes) of everything stored, for a
    /// reader that wants to skip games with no record without touching the
    /// disk once per game.
    pub fn stored_names(&self) -> std::collections::HashSet<String> {
        let mut names = std::collections::HashSet::new();
        let Ok(shards) = std::fs::read_dir(&self.root) else {
            return names;
        };
        for shard in shards.flatten() {
            let Ok(entries) = std::fs::read_dir(shard.path()) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if matches!(
                    path.extension().and_then(|extension| extension.to_str()),
                    Some("json" | "alias")
                ) && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
                {
                    names.insert(stem.to_string());
                }
            }
        }
        names
    }

    /// Loads, changes and saves one record.
    pub fn update<T>(
        &self,
        key: &GameKey,
        change: impl FnOnce(&mut GameRecord) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut record = self.load(key)?;
        let result = change(&mut record)?;
        self.save(&record)?;
        Ok(result)
    }
}

/// Something for the user to look at; never applied by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Suggestion {
    /// A provider record that was not matched by proven evidence.
    UnconfirmedMatch {
        provider: Provider,
        provider_game_id: Option<String>,
        title: Option<String>,
        basis: MatchBasis,
        reason: String,
    },
    /// A used provider record whose title differs from the verified
    /// catalogue name. Informational: nothing is renamed or blocked.
    TitleDiffers {
        provider: Provider,
        provider_title: String,
        verified_name: String,
    },
}

/// Everything awaiting review for one game.
pub fn suggestions(record: &GameRecord, verified: Option<&VerifiedName>) -> Vec<Suggestion> {
    let mut out = Vec::new();
    for (provider, provider_record) in &record.providers {
        match &provider_record.state {
            RecordState::Suggested { reason } => out.push(Suggestion::UnconfirmedMatch {
                provider: *provider,
                provider_game_id: provider_record.provider_game_id.clone(),
                title: provider_record.title.clone(),
                basis: provider_record.basis,
                reason: reason.clone(),
            }),
            state if state.is_used() => {
                if let (Some(title), Some(verified)) = (&provider_record.title, verified)
                    && title_key(title) != title_key(&verified.name)
                {
                    out.push(Suggestion::TitleDiffers {
                        provider: *provider,
                        provider_title: title.clone(),
                        verified_name: verified.name.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// The candidates this record contributes to the shared resolver: the user's
/// corrections as overrides, and every used provider record as provider
/// data. Suggestions and dismissed records contribute nothing. Artwork is
/// only offered when the file is in the cache (or, for a correction, still
/// exists).
pub fn add_candidates(record: &GameRecord, assets: &AssetCache, input: &mut AggregationInput) {
    for (field, manual) in &record.manual_fields {
        input.metadata.push(MetadataCandidate {
            field: *field,
            value: manual.value.clone(),
            provenance: Provenance {
                provider: Provider::Manual,
                source_class: SourceClass::LocalOverride,
                retrieved_at_unix_seconds: manual.set_at_unix_seconds,
                detail: "your correction".to_string(),
                cache_path: None,
            },
        });
    }
    for (kind, manual) in &record.manual_assets {
        if manual.path.is_file() {
            input.artwork.push(ArtworkCandidate {
                kind: *kind,
                path: manual.path.clone(),
                provenance: Provenance {
                    provider: Provider::Manual,
                    source_class: SourceClass::LocalOverride,
                    retrieved_at_unix_seconds: manual.set_at_unix_seconds,
                    detail: "your choice".to_string(),
                    cache_path: Some(manual.path.clone()),
                },
                cached: true,
            });
        }
    }
    for (provider, provider_record) in &record.providers {
        if !provider_record.state.is_used() {
            continue;
        }
        let detail = format!(
            "matched by {}{}",
            provider_record.basis.label(),
            provider_record
                .provider_game_id
                .as_deref()
                .map(|id| format!(" · record {id}"))
                .unwrap_or_default()
        );
        let provenance = |cache_path: Option<PathBuf>| Provenance {
            provider: *provider,
            source_class: SourceClass::ProviderCache,
            retrieved_at_unix_seconds: provider_record.fetched_at_unix_seconds,
            detail: detail.clone(),
            cache_path,
        };
        for (field, value) in &provider_record.fields {
            if !value.trim().is_empty() {
                input.metadata.push(MetadataCandidate {
                    field: *field,
                    value: value.clone(),
                    provenance: provenance(None),
                });
            }
        }
        for reference in &provider_record.assets {
            if let Some(path) = assets.cached(&record.key, *provider, reference) {
                input.artwork.push(ArtworkCandidate {
                    kind: reference.kind,
                    path: path.clone(),
                    provenance: provenance(Some(path)),
                    cached: true,
                });
            }
        }
        input.provider_status.push(ProviderStatus {
            provider: *provider,
            active: true,
            detail: detail.clone(),
        });
    }
}

/// Resolves one game: `base` carries what EmuWiz already knows (verified
/// catalogue facts as [`SourceClass::VerifiedIdentity`], local evidence,
/// local artwork); this record adds corrections and provider data; `policy`
/// orders the providers.
pub fn resolve_game(
    record: &GameRecord,
    assets: &AssetCache,
    mut base: AggregationInput,
    policy: &ProviderPolicy,
) -> ResolvedMetadata {
    add_candidates(record, assets, &mut base);
    resolve_with_priority(base, &policy.enabled_order())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> GameKey {
        GameKey::from_path(Path::new("/games/a.sfc"))
    }

    fn provider_record(
        state: RecordState,
        id: &str,
        fields: &[(MetadataField, &str)],
    ) -> ProviderRecord {
        ProviderRecord {
            provider_game_id: Some(id.to_string()),
            title: Some("Provider Title".to_string()),
            fetched_at_unix_seconds: 100,
            basis: MatchBasis::Hash,
            state,
            fields: fields
                .iter()
                .map(|(field, value)| (*field, value.to_string()))
                .collect(),
            assets: Vec::new(),
        }
    }

    fn verified(field: MetadataField, value: &str) -> MetadataCandidate {
        MetadataCandidate {
            field,
            value: value.to_string(),
            provenance: Provenance {
                provider: Provider::Local,
                source_class: SourceClass::VerifiedIdentity,
                retrieved_at_unix_seconds: 0,
                detail: "No-Intro".to_string(),
                cache_path: None,
            },
        }
    }

    #[test]
    fn a_record_round_trips_and_a_missing_one_is_empty() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        assert!(store.load(&key()).unwrap().is_empty());
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(
                RecordState::Suggested {
                    reason: "title".to_string(),
                },
                "42",
                &[(MetadataField::Genre, "Platform")],
            ),
        );
        record.set_manual_field(MetadataField::Developer, " Nintendo EAD ", 5);
        record
            .provider_ids
            .insert(Provider::SteamGridDb, "9".to_string());
        store.save(&record).unwrap();
        assert_eq!(store.load(&key()).unwrap(), record);
        assert_eq!(
            record.manual_fields[&MetadataField::Developer].value,
            "Nintendo EAD"
        );
        assert!(
            store
                .record_path(&key())
                .starts_with(root.path().join("games"))
        );
    }

    #[test]
    fn a_record_keyed_by_hash_is_found_by_hash_or_by_a_path_it_was_linked_to() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        let sha1 = "6b47bb75d16514b6a476aa0c73a683a2a4c18765";
        let by_hash = GameKey::from_sha1(sha1).unwrap();
        let mut record = GameRecord::new(by_hash.clone());
        record.set_manual_field(MetadataField::Genre, "Mine", 1);
        store.save(&record).unwrap();
        let old = Path::new("/library/snes/old name.sfc");
        let new = Path::new("/library/snes/new name.sfc");
        assert_eq!(store.find(None, old).unwrap(), None);
        store.link_path(old, &by_hash).unwrap();
        store.link_path(old, &by_hash).unwrap();
        assert_eq!(store.find(None, old).unwrap(), Some(record.clone()));
        // After a rename the hash still finds it; the path alone does not.
        assert_eq!(store.find(Some(sha1), new).unwrap(), Some(record.clone()));
        assert_eq!(store.find(None, new).unwrap(), None);
        // A path-keyed record needs no note.
        let by_path = GameKey::from_path(new);
        store.link_path(new, &by_path).unwrap();
        let names = store.stored_names();
        assert!(names.contains(by_hash.as_str()));
        assert!(names.contains(GameKey::from_path(old).as_str()));
        assert!(!names.contains(by_path.as_str()));
    }

    #[test]
    fn a_damaged_or_foreign_record_is_an_error_so_a_save_cannot_erase_corrections() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        let path = store.record_path(&key());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{ damaged").unwrap();
        assert!(store.load(&key()).is_err());
        assert!(
            store
                .update(&key(), |record| {
                    record.set_manual_field(MetadataField::Genre, "x", 1);
                    Ok(())
                })
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{ damaged");

        let other = GameRecord::new(GameKey::from_path(Path::new("/games/b.sfc")));
        std::fs::write(&path, serde_json::to_vec(&other).unwrap()).unwrap();
        assert!(store.load(&key()).is_err());
    }

    #[test]
    fn a_correction_beats_a_verified_fact_which_beats_every_provider() {
        let root = tempfile::tempdir().unwrap();
        let assets = AssetCache::new(root.path());
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(
                RecordState::Accepted,
                "42",
                &[
                    (MetadataField::Title, "Wrong Provider Title"),
                    (MetadataField::Genre, "Platform"),
                    (MetadataField::Developer, "Provider Dev"),
                ],
            ),
        );
        record.set_manual_field(MetadataField::Developer, "My Dev", 5);
        let base = AggregationInput {
            metadata: vec![verified(MetadataField::Title, "Super Mario World (USA)")],
            ..Default::default()
        };
        let resolved = resolve_game(&record, &assets, base, &ProviderPolicy::default());
        assert_eq!(
            resolved.fields[&MetadataField::Title].value,
            "Super Mario World (USA)"
        );
        assert_eq!(resolved.fields[&MetadataField::Developer].value, "My Dev");
        assert_eq!(
            resolved.fields[&MetadataField::Developer]
                .provenance
                .provider,
            Provider::Manual
        );
        assert_eq!(resolved.fields[&MetadataField::Genre].value, "Platform");
        assert_eq!(
            resolved.fields[&MetadataField::Genre].provenance.provider,
            Provider::TheGamesDb
        );
        assert!(
            resolved.fields[&MetadataField::Genre]
                .provenance
                .detail
                .contains("matched by file hash · record 42")
        );
        // The losing provider title is kept as a conflict, not dropped.
        assert!(
            resolved
                .conflicts
                .iter()
                .any(|conflict| conflict.value == "Wrong Provider Title")
        );
    }

    #[test]
    fn provider_priority_decides_between_providers_and_can_be_changed_without_refetching() {
        let root = tempfile::tempdir().unwrap();
        let assets = AssetCache::new(root.path());
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(
                RecordState::Accepted,
                "1",
                &[(MetadataField::Genre, "From TGDB")],
            ),
        );
        record.put_provider_record(
            Provider::Romm,
            provider_record(
                RecordState::Accepted,
                "2",
                &[
                    (MetadataField::Genre, "From RomM"),
                    (MetadataField::Description, "Only RomM has this"),
                ],
            ),
        );
        let mut policy = ProviderPolicy::default();
        policy
            .set_order_from_slugs(&["thegamesdb", "romm"])
            .unwrap();
        let resolved = resolve_game(&record, &assets, AggregationInput::default(), &policy);
        assert_eq!(resolved.fields[&MetadataField::Genre].value, "From TGDB");
        // Fallback: the lower provider still fills what the higher one lacks.
        assert_eq!(
            resolved.fields[&MetadataField::Description].value,
            "Only RomM has this"
        );
        policy
            .set_order_from_slugs(&["romm", "thegamesdb"])
            .unwrap();
        let resolved = resolve_game(&record, &assets, AggregationInput::default(), &policy);
        assert_eq!(resolved.fields[&MetadataField::Genre].value, "From RomM");
    }

    #[test]
    fn a_suggestion_is_not_used_until_confirmed_and_a_dismissed_one_stays_dismissed() {
        let root = tempfile::tempdir().unwrap();
        let assets = AssetCache::new(root.path());
        let mut record = GameRecord::new(key());
        let suggested = || {
            provider_record(
                RecordState::Suggested {
                    reason: "found by title only".to_string(),
                },
                "7",
                &[(MetadataField::Genre, "Guess")],
            )
        };
        assert!(record.put_provider_record(Provider::SteamGridDb, suggested()));
        let resolve = |record: &GameRecord| {
            resolve_game(
                record,
                &assets,
                AggregationInput::default(),
                &ProviderPolicy::default(),
            )
        };
        assert!(resolve(&record).fields.is_empty());
        assert_eq!(suggestions(&record, None).len(), 1);

        record.confirm(Provider::SteamGridDb, 9).unwrap();
        assert_eq!(
            resolve(&record).fields[&MetadataField::Genre].value,
            "Guess"
        );
        assert!(suggestions(&record, None).is_empty());
        // A refresh that only suggests again does not undo the confirmation.
        assert!(!record.put_provider_record(Provider::SteamGridDb, suggested()));
        assert!(record.providers[&Provider::SteamGridDb].state.is_used());

        record.dismiss(Provider::SteamGridDb, 10).unwrap();
        assert!(resolve(&record).fields.is_empty());
        assert!(!record.put_provider_record(Provider::SteamGridDb, suggested()));
        assert!(suggestions(&record, None).is_empty());
        // A different provider game is a new suggestion.
        let mut other = suggested();
        other.provider_game_id = Some("8".to_string());
        assert!(record.put_provider_record(Provider::SteamGridDb, other));
        assert_eq!(suggestions(&record, None).len(), 1);
        assert!(record.confirm(Provider::TheGamesDb, 1).is_err());
    }

    #[test]
    fn not_found_never_erases_a_used_record() {
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(RecordState::Accepted, "1", &[]),
        );
        record.mark_not_found(Provider::TheGamesDb, 50);
        assert!(record.providers.contains_key(&Provider::TheGamesDb));
        assert!(record.not_found.is_empty());
        record.mark_not_found(Provider::SteamGridDb, 50);
        assert_eq!(record.not_found[&Provider::SteamGridDb], 50);
        // A later answer clears the mark.
        record.put_provider_record(
            Provider::SteamGridDb,
            provider_record(RecordState::Accepted, "3", &[]),
        );
        assert!(record.not_found.is_empty());
    }

    #[test]
    fn a_differing_provider_title_is_a_reviewable_note_and_changes_nothing() {
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::Romm,
            provider_record(RecordState::Accepted, "1", &[]),
        );
        let name = VerifiedName {
            name: "Super Mario World (USA)".to_string(),
            source: "No-Intro".to_string(),
        };
        assert_eq!(
            suggestions(&record, Some(&name)),
            vec![Suggestion::TitleDiffers {
                provider: Provider::Romm,
                provider_title: "Provider Title".to_string(),
                verified_name: "Super Mario World (USA)".to_string(),
            }]
        );
        let same = VerifiedName {
            name: "Provider Title (Europe)".to_string(),
            source: "No-Intro".to_string(),
        };
        assert!(suggestions(&record, Some(&same)).is_empty());
    }

    #[test]
    fn artwork_is_offered_only_when_cached_and_a_chosen_picture_wins() {
        let root = tempfile::tempdir().unwrap();
        let assets = AssetCache::new(root.path());
        let mut record = GameRecord::new(key());
        let reference = AssetReference {
            kind: AssetKind::CoverFront,
            url: "https://cdn.thegamesdb.net/images/original/boxart/front/1-1.jpg".to_string(),
        };
        let mut with_asset = provider_record(RecordState::Accepted, "1", &[]);
        with_asset.assets.push(reference.clone());
        record.put_provider_record(Provider::TheGamesDb, with_asset);
        let resolve = |record: &GameRecord| {
            resolve_game(
                record,
                &assets,
                AggregationInput::default(),
                &ProviderPolicy::default(),
            )
        };
        assert!(resolve(&record).artwork.is_empty(), "not downloaded yet");

        // Put a file where the cache would have it.
        let name = crate::metadata_aggregation::artwork_cache_key(
            key().as_str(),
            Provider::TheGamesDb,
            AssetKind::CoverFront,
            &reference.url,
        );
        let cached = root
            .path()
            .join("assets/thegamesdb")
            .join(&name[..2])
            .join(format!("{name}.jpg"));
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, b"\xff\xd8\xff").unwrap();
        let resolved = resolve(&record);
        assert_eq!(resolved.artwork[&AssetKind::CoverFront].path, cached);

        let mine = root.path().join("my-cover.png");
        std::fs::write(&mine, b"x").unwrap();
        record.set_manual_asset(AssetKind::CoverFront, &mine, 3);
        let resolved = resolve(&record);
        assert_eq!(resolved.artwork[&AssetKind::CoverFront].path, mine);
        assert_eq!(
            resolved.artwork[&AssetKind::CoverFront].provenance.provider,
            Provider::Manual
        );
        assert!(record.clear_manual_asset(AssetKind::CoverFront));
        assert_eq!(
            resolve(&record).artwork[&AssetKind::CoverFront].path,
            cached
        );
    }
}
