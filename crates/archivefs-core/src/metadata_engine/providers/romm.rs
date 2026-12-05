//! RomM as one provider among others.
//!
//! This reads the RomM cache EmuWiz already keeps (the NEPTUNE import); it
//! makes no request and works the same whether the RomM server is up, down
//! or gone. A record is tied to a game by the file's path in the cache, or
//! by content hash when RomM stores the same file elsewhere.
//!
//! RomM's own identification of the game is RomM's opinion. Its descriptive
//! fields are used as provider data, below any verified catalogue fact; its
//! title is kept for comparison only; the provider ids it lists are not
//! proven by a hash and are not passed on to other providers.
//!
//! RomM covers stay on the existing RomM artwork path
//! ([`crate::identity_source::artwork`]); this provider offers fields only.

use std::collections::{BTreeMap, HashMap};

use super::super::evidence::MatchBasis;
use super::super::provider::{
    Capabilities, ProviderCandidate, ScrapeOutcome, ScrapeProvider, ScrapeQuery,
};
use crate::identity_source::cache::IdentityCache;
use crate::identity_source::model::{ExternalIdentityRecord, HashAlgorithm};
use crate::metadata_aggregation::{MetadataField, Provider};

const FIELDS: &[MetadataField] = &[
    MetadataField::Description,
    MetadataField::Genre,
    MetadataField::Players,
    MetadataField::Rating,
    MetadataField::ReleaseDate,
];

pub struct RommCacheProvider<'a> {
    cache: Option<&'a IdentityCache>,
    by_sha1: HashMap<String, Vec<usize>>,
    by_path: HashMap<&'a std::path::Path, usize>,
}

impl<'a> RommCacheProvider<'a> {
    /// `cache` is `None` when RomM is not set up or was never imported: the
    /// provider then answers "not configured" and the engine moves on.
    pub fn new(cache: Option<&'a IdentityCache>) -> Self {
        let mut by_sha1: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_path = HashMap::new();
        for (index, record) in cache
            .into_iter()
            .flat_map(|cache| cache.records.iter().enumerate())
        {
            if let Some(path) = record.archivefs_path.as_deref() {
                // First record wins, as in `IdentityCache::record_for_path`.
                by_path.entry(path).or_insert(index);
            }
            if let Some(hash) = record.hash(HashAlgorithm::Sha1) {
                by_sha1
                    .entry(hash.value.to_ascii_lowercase())
                    .or_default()
                    .push(index);
            }
        }
        Self {
            cache,
            by_sha1,
            by_path,
        }
    }

    fn candidate(record: &ExternalIdentityRecord, basis: MatchBasis) -> ProviderCandidate {
        let mut fields = BTreeMap::new();
        let mut put = |field: MetadataField, value: Option<String>| {
            if let Some(value) = value.map(|value| value.trim().to_string())
                && !value.is_empty()
            {
                fields.insert(field, value);
            }
        };
        put(MetadataField::Description, record.synopsis.clone());
        put(
            MetadataField::Genre,
            (!record.genres.is_empty()).then(|| record.genres.join(", ")),
        );
        put(MetadataField::Players, record.players.clone());
        put(
            MetadataField::Rating,
            record.rating.map(|rating| rating.to_string()),
        );
        put(
            MetadataField::ReleaseDate,
            record.release_year.map(|year| year.to_string()),
        );
        ProviderCandidate {
            provider_game_id: Some(record.provider_game_id.clone()),
            title: record.title.clone(),
            platform: record
                .platform_candidate
                .as_deref()
                .filter(|platform| crate::platform::platform_by_id(platform).is_some())
                .map(str::to_string),
            basis: Some(basis),
            fields,
            assets: Vec::new(),
            provider_ids: BTreeMap::new(),
        }
    }
}

impl ScrapeProvider for RommCacheProvider<'_> {
    fn id(&self) -> Provider {
        Provider::Romm
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fields: FIELDS,
            assets: &[],
            provider_ids: false,
        }
    }

    fn lookup(&self, query: &ScrapeQuery<'_>, _now_unix_seconds: u64) -> ScrapeOutcome {
        let Some(cache) = self.cache else {
            return ScrapeOutcome::NotConfigured {
                detail: "RomM is not set up, or its library has not been imported yet".to_string(),
            };
        };
        let evidence = query.evidence;
        if let Some(record) = evidence
            .local_path
            .as_deref()
            .and_then(|path| self.by_path.get(path))
            .map(|index| &cache.records[*index])
        {
            return ScrapeOutcome::Found(vec![Self::candidate(
                record,
                MatchBasis::LinkedLibraryRecord,
            )]);
        }
        // The same content kept under another path in RomM. Several RomM
        // records with one hash and different game ids disagree with each
        // other: none is used.
        if let Some(indexes) = evidence
            .sha1
            .as_deref()
            .and_then(|sha1| self.by_sha1.get(&sha1.to_ascii_lowercase()))
        {
            let records: Vec<&ExternalIdentityRecord> =
                indexes.iter().map(|index| &cache.records[*index]).collect();
            let first = records[0];
            if records
                .iter()
                .all(|record| record.provider_game_id == first.provider_game_id)
                || records.len() == 1
            {
                return ScrapeOutcome::Found(vec![Self::candidate(first, MatchBasis::Hash)]);
            }
            return ScrapeOutcome::NotApplicable {
                detail: "RomM has several different records for this content".to_string(),
            };
        }
        ScrapeOutcome::NotFound
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::evidence::{GameEvidence, GameKey};
    use super::*;
    use crate::identity_source::cache::CACHE_FORMAT_VERSION;
    use crate::identity_source::model::{
        ExternalHash, ExternalVerification, IdentityProvider, MetadataProviderId,
    };
    use std::path::{Path, PathBuf};

    const SHA1: &str = "6b47bb75d16514b6a476aa0c73a683a2a4c18765";

    fn record(game_id: &str, path: Option<&str>, sha1: Option<&str>) -> ExternalIdentityRecord {
        ExternalIdentityRecord {
            provider: IdentityProvider::Romm,
            server_id: "https://romm.example".to_string(),
            provider_platform_id: Some("7".to_string()),
            provider_game_id: game_id.to_string(),
            provider_file_id: None,
            provider_path: "roms/snes/game.sfc".to_string(),
            archivefs_path: path.map(PathBuf::from),
            title: Some("Super Mario Bros. 4".to_string()),
            platform_candidate: Some("SNES".to_string()),
            provider_platform_name: Some("snes".to_string()),
            regions: Vec::new(),
            revision: None,
            hashes: sha1
                .into_iter()
                .filter_map(|value| ExternalHash::parse(HashAlgorithm::Sha1, value))
                .collect(),
            file_size_bytes: None,
            metadata_provider_ids: vec![MetadataProviderId {
                provider: "igdb".to_string(),
                id: "999".to_string(),
            }],
            artwork: None,
            related_files: Vec::new(),
            sibling_game_ids: Vec::new(),
            imported_at_unix_seconds: 1,
            provider_updated_at: None,
            verification: ExternalVerification::ConfirmedExternal,
            conflicts: Vec::new(),
            evidence: Vec::new(),
            synopsis: Some("A dinosaur helps.".to_string()),
            genres: vec!["Platform".to_string(), "Adventure".to_string()],
            players: Some("1-2".to_string()),
            rating: Some(94),
            release_year: Some(1990),
            howlongtobeat: None,
        }
    }

    fn cache(records: Vec<ExternalIdentityRecord>) -> IdentityCache {
        IdentityCache {
            format_version: CACHE_FORMAT_VERSION,
            provider: IdentityProvider::Romm,
            server_id: "https://romm.example".to_string(),
            server_version: None,
            source_fingerprint: "test".to_string(),
            imported_at_unix_seconds: 1,
            platforms: Vec::new(),
            records,
            rejected_hashes: Vec::new(),
            unknown_platforms: Vec::new(),
            server_reported_total: None,
        }
    }

    fn ask(provider: &RommCacheProvider<'_>, path: &str, sha1: Option<&str>) -> ScrapeOutcome {
        let mut evidence = GameEvidence::new(GameKey::from_path(Path::new(path)));
        evidence.local_path = Some(PathBuf::from(path));
        evidence.sha1 = sha1.map(str::to_string);
        provider.lookup(
            &ScrapeQuery {
                evidence: &evidence,
                provider_ids: &BTreeMap::new(),
                want_fields: FIELDS,
                want_assets: &[],
            },
            0,
        )
    }

    #[test]
    fn a_record_linked_by_path_supplies_fields_and_no_unproven_ids() {
        let cache = cache(vec![record("42", Some("/library/snes/smw.sfc"), None)]);
        let provider = RommCacheProvider::new(Some(&cache));
        let ScrapeOutcome::Found(candidates) = ask(&provider, "/library/snes/smw.sfc", None) else {
            panic!("expected the linked record");
        };
        let found = &candidates[0];
        assert_eq!(found.basis, Some(MatchBasis::LinkedLibraryRecord));
        assert_eq!(found.platform.as_deref(), Some("SNES"));
        assert_eq!(found.title.as_deref(), Some("Super Mario Bros. 4"));
        assert_eq!(
            found.fields[&MetadataField::Description],
            "A dinosaur helps."
        );
        assert_eq!(found.fields[&MetadataField::Genre], "Platform, Adventure");
        assert_eq!(found.fields[&MetadataField::Rating], "94");
        assert_eq!(found.fields[&MetadataField::ReleaseDate], "1990");
        assert!(found.provider_ids.is_empty());
        assert!(found.assets.is_empty());
    }

    #[test]
    fn the_same_content_under_another_path_matches_by_hash_unless_romm_disagrees_with_itself() {
        let cache = cache(vec![record("42", Some("/elsewhere/a.sfc"), Some(SHA1))]);
        let provider = RommCacheProvider::new(Some(&cache));
        let ScrapeOutcome::Found(candidates) = ask(
            &provider,
            "/library/snes/smw.sfc",
            Some(&SHA1.to_uppercase()),
        ) else {
            panic!("expected a hash match");
        };
        assert_eq!(candidates[0].basis, Some(MatchBasis::Hash));

        let conflicting = cache_with_conflict();
        let provider = RommCacheProvider::new(Some(&conflicting));
        assert!(matches!(
            ask(&provider, "/library/snes/smw.sfc", Some(SHA1)),
            ScrapeOutcome::NotApplicable { .. }
        ));
    }

    fn cache_with_conflict() -> IdentityCache {
        cache(vec![
            record("42", Some("/elsewhere/a.sfc"), Some(SHA1)),
            record("43", Some("/elsewhere/b.sfc"), Some(SHA1)),
        ])
    }

    #[test]
    fn everything_works_with_romm_absent() {
        let provider = RommCacheProvider::new(None);
        assert!(matches!(
            ask(&provider, "/library/snes/smw.sfc", Some(SHA1)),
            ScrapeOutcome::NotConfigured { .. }
        ));
        let empty = cache(Vec::new());
        let provider = RommCacheProvider::new(Some(&empty));
        assert_eq!(
            ask(&provider, "/library/snes/smw.sfc", Some(SHA1)),
            ScrapeOutcome::NotFound
        );
    }
}
