//! Hasheous as a metadata bridge.
//!
//! The existing Hasheous client ([`crate::identity_source::hasheous`]) is
//! asked by content hash, exactly as it is for identity evidence. Its answer
//! also lists other metadata providers' ids for the same game. Those ids
//! let the engine ask TheGamesDB, SteamGridDB or ScreenScraper for *that*
//! game by id instead of searching by title, which turns a guess into a
//! match proven by the file's hash.
//!
//! Only hashes are sent, plus the user's Hasheous application key when one
//! is set (optional: hash lookups need no key). Nothing here is identity
//! evidence: the ids and the publisher are descriptive only.

use std::cell::Cell;
use std::collections::BTreeMap;

use super::super::evidence::MatchBasis;
use super::super::keys::ProviderKey;
use super::super::provider::{
    Capabilities, ProviderCandidate, ScrapeOutcome, ScrapeProvider, ScrapeQuery,
};
use crate::identity_source::hasheous::client::{
    HasheousClient, HasheousConfig, HasheousLookupOutcome, HasheousRequestError, HasheousTransport,
};
use crate::identity_source::hasheous::dto::{HashLookupResponse, HasheousHashSet};
use crate::metadata_aggregation::{MetadataField, Provider};

/// Hasheous `source` name -> the engine provider that can be asked by id.
fn provider_for_source(source: &str) -> Option<Provider> {
    match source {
        "TheGamesDb" => Some(Provider::TheGamesDb),
        "SteamGridDb" => Some(Provider::SteamGridDb),
        "ScreenScraper" => Some(Provider::ScreenScraper),
        _ => None,
    }
}

/// The ids Hasheous has mapped for this game. Unmapped or failed mappings
/// and ids that are not plain numbers are left out.
pub fn mapped_provider_ids(response: &HashLookupResponse) -> BTreeMap<Provider, String> {
    let mut ids = BTreeMap::new();
    for item in response.metadata.iter().flatten() {
        if item.status.as_deref() != Some("Mapped") {
            continue;
        }
        let Some(provider) = item.source.as_deref().and_then(provider_for_source) else {
            continue;
        };
        let Some(id) = item
            .immutable_id
            .as_deref()
            .or(item.id.as_deref())
            .map(str::trim)
            .filter(|id| {
                !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
            })
        else {
            continue;
        };
        ids.entry(provider).or_insert_with(|| id.to_string());
    }
    ids
}

pub struct HasheousBridge<'a, T: HasheousTransport> {
    config: HasheousConfig,
    transport: &'a T,
    client_key: Option<ProviderKey>,
    key_refused: Cell<bool>,
}

impl<'a, T: HasheousTransport> HasheousBridge<'a, T> {
    pub fn new(transport: &'a T) -> Self {
        Self {
            config: HasheousConfig {
                enabled: true,
                ..HasheousConfig::default()
            },
            transport,
            client_key: None,
            key_refused: Cell::new(false),
        }
    }

    /// Sends the user's Hasheous application key with each lookup. Without
    /// one, lookups are made without a key, as Hasheous allows.
    pub fn with_client_key(mut self, client_key: Option<ProviderKey>) -> Self {
        self.client_key = client_key;
        self
    }

    /// True when Hasheous refused the application key during this run. The
    /// lookup was then repeated without it, and the rest of the run makes
    /// its lookups without it, so a bad key costs one extra request.
    pub fn key_refused(&self) -> bool {
        self.key_refused.get()
    }

    fn ask(
        &self,
        hashes: &HasheousHashSet,
        client_key: Option<&ProviderKey>,
    ) -> Result<HasheousLookupOutcome, HasheousRequestError> {
        match client_key {
            Some(key) => key.with_value(|value| {
                HasheousClient::new(&self.config, self.transport)
                    .with_client_api_key(Some(value))
                    .lookup(hashes, None)
            }),
            None => HasheousClient::new(&self.config, self.transport).lookup(hashes, None),
        }
    }
}

impl<T: HasheousTransport> ScrapeProvider for HasheousBridge<'_, T> {
    fn id(&self) -> Provider {
        Provider::Hasheous
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fields: &[MetadataField::Publisher],
            assets: &[],
            provider_ids: true,
        }
    }

    fn lookup(&self, query: &ScrapeQuery<'_>, _now_unix_seconds: u64) -> ScrapeOutcome {
        let evidence = query.evidence;
        let hashes = HasheousHashSet {
            crc: evidence.crc32.clone(),
            md5: evidence.md5.clone(),
            sha1: evidence.sha1.clone(),
            sha256: None,
        };
        if hashes.is_empty() {
            return ScrapeOutcome::NotApplicable {
                detail: "the game's content hash is not known yet".to_string(),
            };
        }
        let client_key = self.client_key.as_ref().filter(|_| !self.key_refused.get());
        let answer = match self.ask(&hashes, client_key) {
            Err(
                HasheousRequestError::Authentication { .. }
                | HasheousRequestError::PermissionDenied { .. },
            ) if client_key.is_some() => {
                // The key is wrong or revoked; lookups need none.
                self.key_refused.set(true);
                self.ask(&hashes, None)
            }
            answer => answer,
        };
        match answer {
            Ok(HasheousLookupOutcome::NoMatch) => ScrapeOutcome::NotFound,
            Ok(HasheousLookupOutcome::Found(response)) => {
                let mut fields = BTreeMap::new();
                if let Some(publisher) = response
                    .publisher
                    .as_ref()
                    .and_then(|publisher| publisher.name.as_deref())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                {
                    fields.insert(MetadataField::Publisher, publisher.to_string());
                }
                ScrapeOutcome::Found(vec![ProviderCandidate {
                    provider_game_id: None,
                    title: response.name.clone().filter(|name| !name.trim().is_empty()),
                    // Hasheous platform names are not EmuWiz platform ids; a
                    // hash match needs no platform check.
                    platform: None,
                    basis: Some(MatchBasis::Hash),
                    fields,
                    assets: Vec::new(),
                    provider_ids: mapped_provider_ids(&response),
                }])
            }
            Err(HasheousRequestError::RateLimited {
                retry_after_secs, ..
            }) => ScrapeOutcome::RateLimited {
                retry_after_seconds: retry_after_secs,
                detail: "Hasheous asked EmuWiz to slow down".to_string(),
            },
            Err(HasheousRequestError::Disabled | HasheousRequestError::UnsupportedHash) => {
                ScrapeOutcome::NotApplicable {
                    detail: "Hasheous cannot be asked about this game".to_string(),
                }
            }
            Err(error) => ScrapeOutcome::Unavailable {
                detail: error.detail(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::evidence::{GameEvidence, GameKey};
    use super::*;
    use crate::identity_source::hasheous::client::{HasheousHttpResponse, HasheousWireResponse};
    use std::cell::RefCell;
    use std::path::Path;

    struct Fake {
        status: u16,
        body: &'static str,
        seen: RefCell<Vec<(String, Vec<u8>)>>,
    }

    impl HasheousTransport for Fake {
        fn post_json(
            &self,
            url: &str,
            body: &[u8],
        ) -> Result<HasheousHttpResponse, HasheousRequestError> {
            self.seen
                .borrow_mut()
                .push((url.to_string(), body.to_vec()));
            Ok(HasheousHttpResponse {
                status: self.status,
                body: self.body.as_bytes().to_vec(),
                retry_after_secs: None,
            })
        }
    }

    /// Records whether each request carried an application key, and
    /// refuses a key with 401 when told to.
    struct KeyedFake {
        refuse_key: bool,
        keys: RefCell<Vec<Option<String>>>,
        bodies: RefCell<Vec<Vec<u8>>>,
    }

    impl KeyedFake {
        fn new(refuse_key: bool) -> Self {
            Self {
                refuse_key,
                keys: RefCell::new(Vec::new()),
                bodies: RefCell::new(Vec::new()),
            }
        }
    }

    impl HasheousTransport for KeyedFake {
        fn post_json(
            &self,
            url: &str,
            body: &[u8],
        ) -> Result<HasheousHttpResponse, HasheousRequestError> {
            self.post_json_with_client_key(url, body, None)
                .map(Into::into)
        }

        fn post_json_with_client_key(
            &self,
            _url: &str,
            body: &[u8],
            client_api_key: Option<&str>,
        ) -> Result<HasheousWireResponse, HasheousRequestError> {
            self.keys
                .borrow_mut()
                .push(client_api_key.map(str::to_string));
            self.bodies.borrow_mut().push(body.to_vec());
            let refused = self.refuse_key && client_api_key.is_some();
            Ok(HasheousHttpResponse {
                status: if refused { 401 } else { 200 },
                body: if refused {
                    Vec::new()
                } else {
                    FOUND.as_bytes().to_vec()
                },
                retry_after_secs: None,
            }
            .into())
        }
    }

    // Not shaped like any real key.
    const TEST_KEY: &str = "hasheous-test-word";

    #[test]
    fn the_application_key_is_sent_in_its_header_only_when_one_is_set() {
        let transport = KeyedFake::new(false);
        let keyed = HasheousBridge::new(&transport)
            .with_client_key(Some(ProviderKey::parse(TEST_KEY).unwrap()));
        assert!(matches!(
            ask(&keyed, &evidence(true)),
            ScrapeOutcome::Found(_)
        ));
        let keyless = HasheousBridge::new(&transport);
        assert!(matches!(
            ask(&keyless, &evidence(true)),
            ScrapeOutcome::Found(_)
        ));
        assert_eq!(
            *transport.keys.borrow(),
            vec![Some(TEST_KEY.to_string()), None],
            "the key goes with the keyed bridge only; without one Hasheous is asked keyless"
        );
        for body in transport.bodies.borrow().iter() {
            assert!(!String::from_utf8_lossy(body).contains(TEST_KEY));
        }
        assert!(!keyed.key_refused());
        assert!(!format!("{:?}", ProviderKey::parse(TEST_KEY).unwrap()).contains(TEST_KEY));
    }

    #[test]
    fn a_refused_key_is_dropped_for_the_run_and_the_lookup_still_works() {
        let transport = KeyedFake::new(true);
        let bridge = HasheousBridge::new(&transport)
            .with_client_key(Some(ProviderKey::parse(TEST_KEY).unwrap()));
        assert!(matches!(
            ask(&bridge, &evidence(true)),
            ScrapeOutcome::Found(_)
        ));
        assert!(bridge.key_refused());
        assert!(matches!(
            ask(&bridge, &evidence(true)),
            ScrapeOutcome::Found(_)
        ));
        assert_eq!(
            *transport.keys.borrow(),
            vec![Some(TEST_KEY.to_string()), None, None],
            "one refused request, then keyless for the rest of the run"
        );
    }

    const FOUND: &str = r#"{
        "id": 77, "name": "Super Mario World",
        "platform": {"name": "Super Nintendo Entertainment System"},
        "publisher": {"name": "Nintendo"},
        "metadata": [
            {"source": "IGDB", "id": "1070", "status": "Mapped"},
            {"source": "TheGamesDb", "id": "1018", "immutableId": "1018", "status": "Mapped"},
            {"source": "SteamGridDb", "id": "5248889", "status": "Mapped"},
            {"source": "ScreenScraper", "id": "", "status": "NotMapped"},
            {"source": "RetroAchievements", "id": "../x", "status": "Mapped"}
        ]
    }"#;

    fn evidence(with_hash: bool) -> GameEvidence {
        let mut evidence = GameEvidence::new(GameKey::from_path(Path::new("/secret/dir/smw.sfc")));
        if with_hash {
            evidence.sha1 = Some("6b47bb75d16514b6a476aa0c73a683a2a4c18765".to_string());
            evidence.md5 = Some("cdd3c8c37322978ca8669b34bc89c804".to_string());
        }
        evidence.title_hint = Some("smw".to_string());
        evidence
    }

    fn ask<T: HasheousTransport>(
        bridge: &HasheousBridge<'_, T>,
        evidence: &GameEvidence,
    ) -> ScrapeOutcome {
        bridge.lookup(
            &ScrapeQuery {
                evidence,
                provider_ids: &BTreeMap::new(),
                want_fields: &[],
                want_assets: &[],
            },
            0,
        )
    }

    #[test]
    fn a_hash_match_yields_the_mapped_ids_and_the_publisher_and_sends_hashes_only() {
        let transport = Fake {
            status: 200,
            body: FOUND,
            seen: RefCell::new(Vec::new()),
        };
        let bridge = HasheousBridge::new(&transport);
        let ScrapeOutcome::Found(candidates) = ask(&bridge, &evidence(true)) else {
            panic!("expected a match");
        };
        let candidate = &candidates[0];
        assert_eq!(candidate.basis, Some(MatchBasis::Hash));
        assert_eq!(candidate.title.as_deref(), Some("Super Mario World"));
        assert_eq!(candidate.fields[&MetadataField::Publisher], "Nintendo");
        assert_eq!(
            candidate.provider_ids,
            BTreeMap::from([
                (Provider::TheGamesDb, "1018".to_string()),
                (Provider::SteamGridDb, "5248889".to_string()),
            ])
        );
        let seen = transport.seen.borrow();
        let body = String::from_utf8(seen[0].1.clone()).unwrap();
        assert!(body.contains("6b47bb75d16514b6a476aa0c73a683a2a4c18765"));
        for private in ["secret", "smw", "sfc"] {
            assert!(!body.contains(private), "{body}");
            assert!(!seen[0].0.contains(private));
        }
    }

    #[test]
    fn no_match_is_not_found_and_a_game_without_a_hash_is_never_sent() {
        let transport = Fake {
            status: 404,
            body: "",
            seen: RefCell::new(Vec::new()),
        };
        let bridge = HasheousBridge::new(&transport);
        assert_eq!(ask(&bridge, &evidence(true)), ScrapeOutcome::NotFound);
        assert!(matches!(
            ask(&bridge, &evidence(false)),
            ScrapeOutcome::NotApplicable { .. }
        ));
        assert_eq!(transport.seen.borrow().len(), 1);
    }

    #[test]
    fn a_rate_limit_and_a_server_error_are_not_mistaken_for_not_found() {
        let limited = Fake {
            status: 429,
            body: "",
            seen: RefCell::new(Vec::new()),
        };
        assert!(matches!(
            ask(&HasheousBridge::new(&limited), &evidence(true)),
            ScrapeOutcome::RateLimited { .. }
        ));
        let broken = Fake {
            status: 500,
            body: "",
            seen: RefCell::new(Vec::new()),
        };
        assert!(matches!(
            ask(&HasheousBridge::new(&broken), &evidence(true)),
            ScrapeOutcome::Unavailable { .. } | ScrapeOutcome::RateLimited { .. }
        ));
    }
}
