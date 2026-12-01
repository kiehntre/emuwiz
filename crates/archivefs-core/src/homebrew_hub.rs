//! Homebrew Hub (hh.gbdev.io) as a homebrew provider.
//!
//! One bounded metadata request, made only when the person asks, returns the
//! whole public catalogue. Parsing maps it onto the existing provider-neutral
//! [`HomebrewProject`] / [`HomebrewArtifactListing`] types; the fields those
//! types have no room for (developer, description, pictures, kind) travel in
//! [`HomebrewDetails`]. Nothing here downloads a game: see
//! [`crate::homebrew_acquire`] for what may be downloaded and
//! [`crate::homebrew_library`] for importing it.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::homebrew_acquire::{HomebrewKind, recognised_licence, says_demo};
use crate::homebrew_artifact::{
    ArtifactAcquisition, ArtifactAcquisitionMode, ArtifactReleaseProvider, CommercialStatus,
    HomebrewArtifact, HomebrewArtifactListing, HomebrewProject, HomebrewProjectId,
    HomebrewProviderId, PlatformClaim, PlatformClaimEvidence, ProjectDiscoveryProvider,
    RightsEvidence, RightsFact, SourceAvailability,
};

pub const HUB_PROVIDER_ID: &str = "homebrew-hub";
pub const HUB_HOST: &str = "hh3.gbdev.io";
pub const HUB_NAME: &str = "Homebrew Hub";
/// Asks for more entries than the catalogue holds, so one request is enough;
/// a catalogue that outgrows it is reported as incomplete, never hidden.
const CATALOGUE_URL: &str = "https://hh3.gbdev.io/api/search?results=5000";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_CATALOGUE_BYTES: usize = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const MAX_TEXT: usize = 8 * 1024;
const MAX_PICTURES: usize = 8;

/// The Hub's own per-system databases. Anything else is not followed.
const BASE_PATHS: &[&str] = &["database-gb", "database-gba", "database-nes"];
/// Hub platform tag, ROM extensions, EmuWiz platform id.
const PLATFORMS: &[(&str, &[&str], &str)] = &[
    ("GB", &["gb"], "Game Boy"),
    ("GBC", &["gbc", "cgb"], "Game Boy Color"),
    ("GBA", &["gba"], "Game Boy Advance"),
    ("NES", &["nes"], "NES"),
];

/// What a provider says about a title beyond the shared metadata model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomebrewDetails {
    pub kind: HomebrewKind,
    pub developers: Vec<String>,
    pub description: Option<String>,
    /// As recorded: `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    pub released: Option<String>,
    pub tags: Vec<String>,
    /// The developer's own page for the game, when the provider records one.
    pub official_page: Option<String>,
    pub picture_urls: Vec<String>,
    pub work_in_progress: bool,
    pub adult: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubEntry {
    pub project: HomebrewProject,
    pub listing: HomebrewArtifactListing,
    pub details: HomebrewDetails,
}

impl HubEntry {
    /// The recorded platform of the title's first build, if it is one EmuWiz knows.
    pub fn platform(&self) -> Option<&str> {
        self.listing
            .artifacts
            .first()?
            .platform_claims
            .first()
            .map(|claim| claim.platform.as_str())
    }
}

#[derive(Debug)]
pub enum HubError {
    Transport(String),
    HttpStatus(u16),
    TooLarge,
    Malformed(String),
    Io(String),
    ProjectNotFound(String),
    WrongProvider(String),
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(detail) => write!(f, "Homebrew Hub could not be reached: {detail}"),
            Self::HttpStatus(status) => write!(f, "Homebrew Hub answered with HTTP {status}"),
            Self::TooLarge => f.write_str("the Homebrew Hub catalogue is larger than EmuWiz reads"),
            Self::Malformed(detail) => {
                write!(f, "the Homebrew Hub catalogue could not be read: {detail}")
            }
            Self::Io(detail) => f.write_str(detail),
            Self::ProjectNotFound(id) => write!(f, "not in the Homebrew Hub catalogue: {id:?}"),
            Self::WrongProvider(id) => write!(f, "belongs to a different provider: {id:?}"),
        }
    }
}

impl std::error::Error for HubError {}

/// One metadata request. Abstracted so tests never touch the network.
pub trait HubTransport {
    fn catalogue(&self, url: &str) -> Result<Vec<u8>, HubError>;
}

#[derive(Clone, Debug)]
pub struct UreqHubTransport {
    agent: ureq::Agent,
}

impl UreqHubTransport {
    pub fn new() -> Self {
        let config = crate::http_agent::config(|builder| {
            builder
                .https_only(true)
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_global(Some(REQUEST_TIMEOUT))
        });
        Self {
            agent: config.new_agent(),
        }
    }
}

impl Default for UreqHubTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HubTransport for UreqHubTransport {
    fn catalogue(&self, url: &str) -> Result<Vec<u8>, HubError> {
        let mut response = self
            .agent
            .get(url)
            .header("Accept", "application/json")
            .header("User-Agent", concat!("EmuWiz/", env!("CARGO_PKG_VERSION")))
            .call()
            .map_err(|error| HubError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(HubError::HttpStatus(status));
        }
        let mut body = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_CATALOGUE_BYTES as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|error| HubError::Transport(error.to_string()))?;
        if body.len() > MAX_CATALOGUE_BYTES {
            return Err(HubError::TooLarge);
        }
        Ok(body)
    }
}

#[derive(Serialize, Deserialize)]
struct SavedCatalogue {
    schema_version: u32,
    fetched_at_unix: u64,
    /// The Hub's own response, unchanged.
    response: Value,
}

/// An immutable snapshot of the Hub's catalogue.
#[derive(Clone, Debug)]
pub struct HubCatalogue {
    provider: HomebrewProviderId,
    entries: BTreeMap<String, HubEntry>,
    pub fetched_at_unix: u64,
    /// Entries the Hub holds that this snapshot does not show.
    pub not_shown: usize,
}

impl HubCatalogue {
    /// Fetches, checks and saves the catalogue. A failure leaves any saved copy alone.
    pub fn refresh(
        transport: &dyn HubTransport,
        saved: &Path,
        now_unix: u64,
    ) -> Result<Self, HubError> {
        let body = transport.catalogue(CATALOGUE_URL)?;
        let response: Value =
            serde_json::from_slice(&body).map_err(|e| HubError::Malformed(e.to_string()))?;
        let catalogue = Self::from_response(&response, now_unix)?;
        let bytes = serde_json::to_vec(&SavedCatalogue {
            schema_version: 1,
            fetched_at_unix: now_unix,
            response,
        })
        .map_err(|e| HubError::Malformed(e.to_string()))?;
        crate::homebrew_library::write_atomic(saved, &bytes)
            .map_err(|e| HubError::Io(format!("could not save the catalogue: {e}")))?;
        Ok(catalogue)
    }

    /// The saved copy, with no network use. `Ok(None)` when there is none yet.
    pub fn load_saved(saved: &Path) -> Result<Option<Self>, HubError> {
        let file = match std::fs::File::open(saved) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(HubError::Io(error.to_string())),
        };
        let mut bytes = Vec::new();
        file.take(MAX_CATALOGUE_BYTES as u64 * 2)
            .read_to_end(&mut bytes)
            .map_err(|e| HubError::Io(e.to_string()))?;
        let saved: SavedCatalogue =
            serde_json::from_slice(&bytes).map_err(|e| HubError::Malformed(e.to_string()))?;
        if saved.schema_version != 1 {
            return Err(HubError::Malformed("unknown saved version".into()));
        }
        Self::from_response(&saved.response, saved.fetched_at_unix).map(Some)
    }

    pub fn from_response(response: &Value, fetched_at_unix: u64) -> Result<Self, HubError> {
        let provider = HomebrewProviderId::new(HUB_PROVIDER_ID)
            .map_err(|e| HubError::Malformed(e.to_string()))?;
        let rows = response
            .get("entries")
            .and_then(Value::as_array)
            .ok_or_else(|| HubError::Malformed("no entries".into()))?;
        let total = response
            .get("results")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(rows.len())
            .max(rows.len());
        let mut entries = BTreeMap::new();
        for row in rows.iter().take(MAX_ENTRIES) {
            if let Some(entry) = entry(row, &provider) {
                entries.insert(entry.project.id.provider_id.clone(), entry);
            }
        }
        if entries.is_empty() {
            return Err(HubError::Malformed("no usable entries".into()));
        }
        Ok(Self {
            provider,
            not_shown: total - entries.len(),
            entries,
            fetched_at_unix,
        })
    }

    pub fn entries(&self) -> impl Iterator<Item = &HubEntry> {
        self.entries.values()
    }

    fn entry(&self, id: &HomebrewProjectId) -> Result<&HubEntry, HubError> {
        if id.provider != self.provider {
            return Err(HubError::WrongProvider(id.provider.to_string()));
        }
        self.entries
            .get(&id.provider_id)
            .ok_or_else(|| HubError::ProjectNotFound(id.provider_id.clone()))
    }
}

impl ProjectDiscoveryProvider for HubCatalogue {
    type Error = HubError;
    fn provider(&self) -> &HomebrewProviderId {
        &self.provider
    }
    fn discover_projects(&self, query: &str) -> Result<Vec<HomebrewProject>, HubError> {
        let query = query.trim().to_lowercase();
        Ok(self
            .entries
            .values()
            .filter(|e| e.project.title.to_lowercase().contains(&query))
            .map(|e| e.project.clone())
            .collect())
    }
}

impl ArtifactReleaseProvider for HubCatalogue {
    type Error = HubError;
    fn provider(&self) -> &HomebrewProviderId {
        &self.provider
    }
    fn artifact_releases(
        &self,
        project: &HomebrewProjectId,
    ) -> Result<Vec<HomebrewArtifactListing>, HubError> {
        Ok(vec![self.entry(project)?.listing.clone()])
    }
}

fn text(row: &Value, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).and_then(bounded)
}

fn bounded(text: &str) -> Option<String> {
    let text: String = text.trim().chars().take(MAX_TEXT).collect();
    (!text.is_empty()).then_some(text)
}

fn web_link(text: &str) -> Option<String> {
    let url = Url::parse(text.trim()).ok()?;
    (matches!(url.scheme(), "https" | "http")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

/// A field that is a string, an object with `name`/`link`, or a list of either.
fn several(row: &Value, key: &str, inner: &str) -> Vec<String> {
    fn one(value: &Value, inner: &str) -> Option<String> {
        value
            .as_str()
            .or_else(|| value.get(inner).and_then(Value::as_str))
            .and_then(bounded)
    }
    match row.get(key) {
        Some(Value::Array(items)) => items.iter().filter_map(|v| one(v, inner)).collect(),
        Some(value) => one(value, inner).into_iter().collect(),
        None => Vec::new(),
    }
}

/// `https://hh3.gbdev.io/static/<base>/entries/<slug>/<file>`, or nothing for
/// a file name that tries to leave its entry.
fn file_url(base: &str, slug: &str, file: &str) -> Option<String> {
    if !BASE_PATHS.contains(&base) || file.contains('\\') {
        return None;
    }
    let mut url = Url::parse(&format!("https://{HUB_HOST}/static")).ok()?;
    {
        let mut path = url.path_segments_mut().ok()?;
        for segment in [base, "entries", slug].into_iter().chain(file.split('/')) {
            if segment.is_empty()
                || segment == "."
                || segment == ".."
                || segment.chars().any(char::is_control)
            {
                return None;
            }
            path.push(segment);
        }
    }
    Some(url.to_string())
}

fn platform_for(row: &Value, extension: &str) -> Option<PlatformClaim> {
    // The Hub's tag names the console; which of GB/GBC a file boots on is
    // decided from its own header when it is imported.
    if let Some(tag) = row.get("platform").and_then(Value::as_str)
        && let Some((_, _, platform)) = PLATFORMS.iter().find(|(known, ..)| *known == tag)
    {
        return Some(PlatformClaim {
            platform: (*platform).into(),
            evidence: PlatformClaimEvidence::ReleaseMetadata(format!(
                "{HUB_NAME} lists it as {tag}"
            )),
        });
    }
    PLATFORMS
        .iter()
        .find(|(_, extensions, _)| extensions.contains(&extension))
        .map(|(_, _, platform)| PlatformClaim {
            platform: (*platform).into(),
            evidence: PlatformClaimEvidence::Extension(extension.into()),
        })
}

fn kind(row: &Value, title: &str, main_file: &str, main_note: &str) -> HomebrewKind {
    let demo = [title, main_file, main_note].into_iter().any(says_demo);
    let commercial = row.get("commercial").and_then(Value::as_bool) == Some(true);
    match row.get("typetag").and_then(Value::as_str) {
        Some("hackrom") => HomebrewKind::Modification,
        Some("tool" | "music") => HomebrewKind::Tool,
        Some("demo") if !commercial => HomebrewKind::Showcase,
        _ if commercial => HomebrewKind::Commercial,
        Some("game") if demo => HomebrewKind::GameDemo,
        Some("game") => HomebrewKind::Free,
        _ => HomebrewKind::Unknown,
    }
}

fn entry(row: &Value, provider: &HomebrewProviderId) -> Option<HubEntry> {
    let slug = text(row, "slug").filter(|slug| {
        slug.len() <= 128
            && slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    })?;
    let title = text(row, "title")?;
    let base = text(row, "basepath")?;
    let hub_page = format!("https://hh.gbdev.io/game/{slug}");
    let id = HomebrewProjectId {
        provider: provider.clone(),
        provider_id: slug.clone(),
    };

    let mut files: Vec<(&str, String, &Value)> = row
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|file| {
            let name = file.get("filename").and_then(Value::as_str)?;
            let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
            PLATFORMS
                .iter()
                .any(|(_, known, _)| known.contains(&extension.as_str()))
                .then_some((name, extension, file))
        })
        .collect();
    let flagged = |file: &Value, key: &str| file.get(key).and_then(Value::as_bool) == Some(true);
    files.sort_by_key(|(_, _, f)| (!flagged(f, "default"), !flagged(f, "playable")));
    files.truncate(32);

    let note = |file: &Value| text(file, "description").unwrap_or_default();
    let kind = kind(
        row,
        &title,
        files.first().map_or("", |f| f.0),
        &files.first().map(|f| note(f.2)).unwrap_or_default(),
    );

    let licence = text(row, "gameLicense").or_else(|| text(row, "license"));
    let asset_licence = text(row, "assetsLicense").or_else(|| text(row, "assetLicense"));
    let fact = |value: &Option<String>, what: &str| match value {
        Some(value) => RightsFact::Known {
            value: value.clone(),
            evidence: format!("{what} recorded in the {HUB_NAME} entry {hub_page}"),
        },
        None => RightsFact::Unknown,
    };
    let repository = text(row, "repository").as_deref().and_then(web_link);
    let rights = RightsEvidence {
        software_licence: fact(&licence, "licence"),
        asset_licence: fact(&asset_licence, "asset licence"),
        redistribution: RightsFact::Unknown,
        commercial_status: match row.get("commercial").and_then(Value::as_bool) {
            Some(commercial) => RightsFact::Known {
                value: if commercial {
                    CommercialStatus::Commercial
                } else {
                    CommercialStatus::NonCommercial
                },
                evidence: format!("recorded in the {HUB_NAME} entry {hub_page}"),
            },
            None => RightsFact::Unknown,
        },
        source_availability: match &repository {
            Some(url) => RightsFact::Known {
                value: SourceAvailability::Available {
                    source_url: Some(url.clone()),
                },
                evidence: format!("repository recorded in the {HUB_NAME} entry {hub_page}"),
            },
            None => RightsFact::Unknown,
        },
    };
    let licensed = [licence.as_deref(), asset_licence.as_deref()]
        .into_iter()
        .flatten()
        .all(|text| recognised_licence(text).is_some())
        && licence.is_some();
    let artifacts: Vec<HomebrewArtifact> = files
        .iter()
        .filter_map(|(name, extension, _)| {
            let url = file_url(&base, &slug, name)?;
            Some(HomebrewArtifact {
                provider_asset_id: (*name).into(),
                filename: name.rsplit('/').next().unwrap_or(name).into(),
                size_bytes: None,
                acquisition: ArtifactAcquisition {
                    source_page_url: hub_page.clone(),
                    link_url: Some(url),
                    mode: if licensed
                        && (kind.may_be_downloaded()
                            || kind == HomebrewKind::Commercial && says_demo(name))
                    {
                        ArtifactAcquisitionMode::DirectPermitted
                    } else {
                        ArtifactAcquisitionMode::BrowserRequired
                    },
                },
                provider_digest: None,
                platform_claims: platform_for(row, extension).into_iter().collect(),
                rights: rights.clone(),
            })
        })
        .collect();

    let official_page = ["gameWebsite", "website"]
        .iter()
        .flat_map(|key| {
            several(row, key, "link")
                .into_iter()
                .chain(several(row, key, "url"))
        })
        .chain(several(row, "developer", "link"))
        .chain(several(row, "devWebsite", "link"))
        .find_map(|link| web_link(&link))
        .or(repository);
    let description = text(row, "description");
    let adult = row.get("nsfw").and_then(Value::as_bool) == Some(true);
    Some(HubEntry {
        project: HomebrewProject {
            id: id.clone(),
            title,
            summary: description.clone(),
            source_page_url: hub_page,
            links: Vec::new(),
            rights,
        },
        listing: HomebrewArtifactListing {
            project: id,
            release: None,
            artifacts,
        },
        details: HomebrewDetails {
            kind,
            developers: several(row, "developer", "name"),
            description,
            released: text(row, "date").filter(|d| d.len() <= 10),
            tags: several(row, "tags", "name"),
            official_page,
            picture_urls: if adult {
                Vec::new()
            } else {
                pictures(row, &base, &slug)
            },
            work_in_progress: row.get("wip").and_then(Value::as_bool) == Some(true),
            adult,
        },
    })
}

/// Pictures in a format EmuWiz can show, cover first.
fn pictures(row: &Value, base: &str, slug: &str) -> Vec<String> {
    let cover = row.get("cover").and_then(Value::as_str);
    let mut names: Vec<&str> = row
        .get("screenshots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    names.sort_by_key(|name| !name.to_ascii_lowercase().contains("cover"));
    let mut urls = Vec::new();
    for name in cover.into_iter().chain(names) {
        let shown = name.rsplit_once('.').is_some_and(|(_, extension)| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp"
            )
        });
        if shown
            && let Some(url) = file_url(base, slug, name)
            && !urls.contains(&url)
        {
            urls.push(url);
        }
    }
    urls.truncate(MAX_PICTURES);
    urls
}

#[cfg(test)]
#[path = "homebrew_hub/tests.rs"]
mod tests;
