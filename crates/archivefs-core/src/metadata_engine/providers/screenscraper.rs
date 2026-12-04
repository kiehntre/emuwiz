//! The existing ScreenScraper client as an engine provider.
//!
//! Nothing new talks to ScreenScraper: this adapter calls
//! [`crate::identity_source::screenscraper::ScreenScraperClient`] and maps
//! its answer. A game is asked for by its ScreenScraper id when Hasheous
//! mapped one from the file's hash (a proven match); otherwise by title,
//! which ScreenScraper answers across platforms, so the result is only ever
//! a suggestion.
//!
//! ScreenScraper media addresses need the account's credentials, so no
//! artwork is offered here: the engine never stores an address that carries
//! a credential.

use std::collections::BTreeMap;

use super::super::evidence::MatchBasis;
use super::super::provider::{
    Capabilities, ProviderCandidate, ScrapeOutcome, ScrapeProvider, ScrapeQuery,
};
use crate::identity_source::screenscraper::{
    EnrichedField, LookupKind, LookupOutcome, ScreenScraperClient, ScreenScraperEnrichment,
    ScreenScraperError, ScreenScraperLookup, ScreenScraperTransport,
};
use crate::metadata_aggregation::{MetadataField, Provider};

const FIELDS: &[MetadataField] = &[
    MetadataField::Description,
    MetadataField::ReleaseDate,
    MetadataField::Developer,
    MetadataField::Publisher,
    MetadataField::Genre,
    MetadataField::Players,
    MetadataField::Rating,
];
const MAX_CANDIDATES: usize = 5;

pub struct ScreenScraperProvider<'a, T> {
    client: &'a ScreenScraperClient<T>,
}

impl<'a, T> ScreenScraperProvider<'a, T> {
    pub fn new(client: &'a ScreenScraperClient<T>) -> Self {
        Self { client }
    }
}

fn candidate(enrichment: ScreenScraperEnrichment, basis: MatchBasis) -> ProviderCandidate {
    let mut fields = BTreeMap::new();
    let mut put = |field: MetadataField, value: Option<EnrichedField>| {
        if let Some(value) = value.map(|value| value.value.trim().to_string())
            && !value.is_empty()
        {
            fields.insert(field, value);
        }
    };
    put(MetadataField::Description, enrichment.description);
    put(MetadataField::ReleaseDate, enrichment.release_date);
    put(MetadataField::Developer, enrichment.developer);
    put(MetadataField::Publisher, enrichment.publisher);
    put(MetadataField::Genre, enrichment.genre);
    put(MetadataField::Players, enrichment.players);
    put(MetadataField::Rating, enrichment.rating);
    ProviderCandidate {
        provider_game_id: Some(enrichment.provider_game_id),
        title: enrichment.title.map(|title| title.value),
        // The client does not report the record's platform.
        platform: None,
        basis: Some(basis),
        fields,
        assets: Vec::new(),
        provider_ids: BTreeMap::new(),
    }
}

impl<T: ScreenScraperTransport> ScrapeProvider for ScreenScraperProvider<'_, T> {
    fn id(&self) -> Provider {
        Provider::ScreenScraper
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fields: FIELDS,
            assets: &[],
            provider_ids: false,
        }
    }

    fn lookup(&self, query: &ScrapeQuery<'_>, _now_unix_seconds: u64) -> ScrapeOutcome {
        let by_id = query
            .provider_ids
            .get(&Provider::ScreenScraper)
            .and_then(|id| id.parse::<u64>().ok());
        let (kind, input, basis) = match by_id {
            Some(game_id) => (
                LookupKind::GameById { game_id },
                ScreenScraperLookup::default(),
                MatchBasis::ProviderIdFromHash,
            ),
            None => {
                let Some(title) = query.evidence.search_title() else {
                    return ScrapeOutcome::NotApplicable {
                        detail: "the game has no title to search for".to_string(),
                    };
                };
                (
                    LookupKind::Search,
                    ScreenScraperLookup {
                        title: Some(title),
                        ..ScreenScraperLookup::default()
                    },
                    MatchBasis::TitleOnly,
                )
            }
        };
        match self.client.lookup(kind, &input) {
            Ok(LookupOutcome::Candidates { candidates, .. }) => ScrapeOutcome::Found(
                candidates
                    .into_iter()
                    .take(MAX_CANDIDATES)
                    .map(|enrichment| candidate(enrichment, basis))
                    .collect(),
            ),
            Ok(LookupOutcome::NoResult { .. }) | Err(ScreenScraperError::NoResult) => {
                ScrapeOutcome::NotFound
            }
            Err(ScreenScraperError::Disabled | ScreenScraperError::MissingCredentials) => {
                ScrapeOutcome::NotConfigured {
                    detail: "ScreenScraper is not set up. Add your account under Settings."
                        .to_string(),
                }
            }
            Err(ScreenScraperError::Authentication { .. }) => ScrapeOutcome::NotConfigured {
                detail: "ScreenScraper did not accept the saved account".to_string(),
            },
            Err(ScreenScraperError::QuotaExhausted { retry_after, .. }) => {
                ScrapeOutcome::RateLimited {
                    retry_after_seconds: retry_after.map(|wait| wait.as_secs()),
                    detail: "the ScreenScraper quota for today is used up".to_string(),
                }
            }
            Err(ScreenScraperError::Temporary { retry_after, .. }) => ScrapeOutcome::RateLimited {
                retry_after_seconds: retry_after.map(|wait| wait.as_secs()).or(Some(300)),
                detail: "ScreenScraper is busy".to_string(),
            },
            // Never the provider's own text: a request address holds the
            // account's credentials.
            Err(ScreenScraperError::Network { .. }) => ScrapeOutcome::Unavailable {
                detail: "ScreenScraper could not be reached".to_string(),
            },
            Err(
                ScreenScraperError::MalformedResponse { .. }
                | ScreenScraperError::ResponseTooLarge { .. }
                | ScreenScraperError::InvalidRequest { .. },
            ) => ScrapeOutcome::Unavailable {
                detail: "ScreenScraper's answer could not be used".to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::evidence::{GameEvidence, GameKey};
    use super::*;
    use crate::identity_source::screenscraper::{
        ProviderResponse, ScreenScraperConfig, ScreenScraperCredentials, ScreenScraperSecret,
    };
    use std::cell::RefCell;
    use std::path::Path;
    use std::time::Duration;

    struct Fake {
        status: u16,
        body: &'static str,
        urls: RefCell<Vec<String>>,
    }

    impl ScreenScraperTransport for Fake {
        fn get(
            &self,
            url: &str,
            _max_bytes: usize,
            _timeout: Duration,
        ) -> Result<ProviderResponse, ScreenScraperError> {
            self.urls.borrow_mut().push(url.to_string());
            Ok(ProviderResponse {
                status: self.status,
                headers: BTreeMap::from([(
                    "content-type".to_string(),
                    "application/json".to_string(),
                )]),
                body: self.body.as_bytes().to_vec(),
                retry_after: None,
            })
        }
    }

    const GAME: &str = r#"{"jeu":{"id":1234,"nom":"Super Mario World",
        "synopsis":"Mario rides a dinosaur.","editeur":"Nintendo","joueurs":"1-2"}}"#;

    fn client(fake: Fake, with_account: bool) -> ScreenScraperClient<Fake> {
        let credentials = with_account.then(|| {
            // Not real credentials: plain test words.
            ScreenScraperCredentials::new(
                "dev-test",
                ScreenScraperSecret::parse("dev-test-word").unwrap(),
                None,
                None,
            )
            .unwrap()
        });
        ScreenScraperClient::new(
            ScreenScraperConfig {
                enabled: true,
                ..ScreenScraperConfig::default()
            },
            credentials,
            fake,
        )
    }

    fn ask(client: &ScreenScraperClient<Fake>, ids: &BTreeMap<Provider, String>) -> ScrapeOutcome {
        let mut evidence = GameEvidence::new(GameKey::from_path(Path::new("/games/smw.sfc")));
        evidence.title_hint = Some("Super Mario World (USA)".to_string());
        evidence.send_unverified_name = true;
        ScreenScraperProvider::new(client).lookup(
            &ScrapeQuery {
                evidence: &evidence,
                provider_ids: ids,
                want_fields: FIELDS,
                want_assets: &[],
            },
            0,
        )
    }

    #[test]
    fn an_id_from_a_hash_lookup_is_asked_by_id_and_is_a_proven_match() {
        let client = client(
            Fake {
                status: 200,
                body: GAME,
                urls: RefCell::new(Vec::new()),
            },
            true,
        );
        let ids = BTreeMap::from([(Provider::ScreenScraper, "1234".to_string())]);
        let outcome = ask(&client, &ids);
        let ScrapeOutcome::Found(candidates) = outcome else {
            panic!("expected the game, got {outcome:?}");
        };
        assert_eq!(candidates[0].basis, Some(MatchBasis::ProviderIdFromHash));
        assert_eq!(candidates[0].provider_game_id.as_deref(), Some("1234"));
        assert!(candidates[0].assets.is_empty());
        assert_eq!(
            candidates[0].fields[&MetadataField::Description],
            "Mario rides a dinosaur."
        );
        assert_eq!(candidates[0].fields[&MetadataField::Publisher], "Nintendo");
    }

    #[test]
    fn without_an_account_nothing_is_requested() {
        let client = client(
            Fake {
                status: 200,
                body: GAME,
                urls: RefCell::new(Vec::new()),
            },
            false,
        );
        assert!(matches!(
            ask(&client, &BTreeMap::new()),
            ScrapeOutcome::NotConfigured { .. }
        ));
    }

    #[test]
    fn a_used_up_quota_is_a_rate_limit_and_no_message_carries_credentials() {
        let client = client(
            Fake {
                status: 430,
                body: "",
                urls: RefCell::new(Vec::new()),
            },
            true,
        );
        let outcome = ask(&client, &BTreeMap::new());
        assert!(
            matches!(outcome, ScrapeOutcome::RateLimited { .. }),
            "{outcome:?}"
        );
        assert!(!format!("{outcome:?}").contains("dev-test"));
    }
}
