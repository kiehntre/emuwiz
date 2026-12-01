//! Pure projection of homebrew catalogue/release metadata into display rows.
//! No I/O: everything shown is a recorded claim with its stated basis.

use archivefs_core::{
    homebrew_acquire::{
        CatalogueOrigin, Decision, DeveloperRelease, HomebrewKind, Offer, decide,
        recorded_github_repository,
    },
    homebrew_artifact::{
        ArtifactAcquisitionMode, ArtifactChecksumAlgorithm, HomebrewArtifact,
        HomebrewArtifactListing, HomebrewProject, PlatformClaim, PlatformClaimEvidence,
        RedistributionPermission, RightsEvidence, RightsFact,
    },
    homebrew_catalogue::LocalHomebrewRecord,
    homebrew_github::{GithubReleaseDetails, GithubRepositoryFacts},
    homebrew_hub::{HUB_NAME, HubEntry},
    homebrew_library::ImportDetails,
};
use std::collections::BTreeSet;

const MAX_TEXT: usize = 300;
const MAX_DESCRIPTION: usize = 6000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub key: String,
    pub title: String,
    pub summary: Option<String>,
    pub source: String,
    pub source_page_url: String,
    pub platforms: Vec<String>,
    pub releases: Vec<Release>,
    pub licence: Vec<String>,
    pub provenance: Vec<String>,
    pub compatibility: Vec<String>,
    /// The GitHub `owner/repository` this entry's source points at, when its
    /// own recorded source says so. Only used to offer an explicit lookup.
    pub github_repository: Option<String>,
    pub kind: HomebrewKind,
    pub developers: Vec<String>,
    pub released: Option<String>,
    pub tags: Vec<String>,
    pub official_page: Option<String>,
    pub picture_urls: Vec<String>,
    /// Something to know before choosing it: unfinished, adult content.
    pub notes: Vec<&'static str>,
    pub project: Option<(CatalogueOrigin, HomebrewProject)>,
    pub offers: Vec<FileOffer>,
}

/// One file and whether EmuWiz may fetch it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileOffer {
    pub release: Option<String>,
    pub filename: String,
    pub decision: Decision,
}

impl Entry {
    /// Two catalogues can list one title; downloads are recorded per provider id.
    pub fn import_details(&self) -> ImportDetails {
        ImportDetails {
            title: self.title.clone(),
            developer: (!self.developers.is_empty()).then(|| self.developers.join(", ")),
            description: self.summary.clone(),
            released: self.released.clone(),
            picture_urls: self.picture_urls.clone(),
        }
    }

    pub fn can_download(&self) -> bool {
        self.offers
            .iter()
            .any(|offer| matches!(offer.decision, Decision::Allowed(_)))
    }

    /// Why not, when nothing can be fetched here.
    pub fn refusal(&self) -> &str {
        self.offers
            .iter()
            .find_map(|offer| match &offer.decision {
                Decision::OfficialPage(reason) => Some(reason.as_str()),
                Decision::Allowed(_) => None,
            })
            .unwrap_or("No file EmuWiz can fetch is listed. See the developer's page.")
    }

    pub fn page(&self) -> &str {
        self.official_page
            .as_deref()
            .unwrap_or(&self.source_page_url)
    }
}

pub(super) fn offers(
    listings: &[HomebrewArtifactListing],
    kind: HomebrewKind,
    offer: impl for<'a> Fn(&'a HomebrewArtifactListing) -> Offer<'a>,
) -> Vec<FileOffer> {
    listings
        .iter()
        .flat_map(|listing| {
            let release = listing
                .release
                .as_ref()
                .and_then(|r| r.tag.as_deref().or(r.version.as_deref()))
                .map(clean);
            let source = offer(listing);
            listing
                .artifacts
                .iter()
                .map(move |artifact| FileOffer {
                    release: release.clone(),
                    filename: clean(&artifact.filename),
                    decision: decide(source, kind, artifact),
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The developer's releases, for an entry whose own record names the repository.
pub(super) fn developer_offers(
    entry: &Entry,
    repository: &GithubRepositoryFacts,
    listings: &[HomebrewArtifactListing],
) -> Vec<FileOffer> {
    let developer = entry
        .project
        .as_ref()
        .and_then(|(origin, project)| DeveloperRelease::verify(*origin, project, repository));
    let mut found = offers(listings, entry.kind, |release| Offer::Github {
        release,
        developer: developer.as_ref(),
    });
    // Newest release first, games before source bundles and tools.
    found.retain(|f| match &f.decision {
        Decision::Allowed(_) => true,
        Decision::OfficialPage(reason) => !reason.contains("this kind of file"),
    });
    found
}

pub(super) fn from_hub(hub: &HubEntry) -> Entry {
    let project = &hub.project;
    let listings = [hub.listing.clone()];
    let refs: Vec<&HomebrewArtifactListing> = listings.iter().collect();
    let mut notes = Vec::new();
    if hub.details.work_in_progress {
        notes.push("Unfinished: its developer is still working on it.");
    }
    if hub.details.adult {
        notes.push("Adult content.");
    }
    Entry {
        key: format!("{}/{}", project.id.provider, project.id.provider_id),
        title: clean(&project.title),
        summary: hub.details.description.as_deref().map(clean_long),
        source: HUB_NAME.into(),
        source_page_url: project.source_page_url.clone(),
        platforms: platforms(&refs),
        releases: releases(&refs),
        licence: rights_lines(&project.rights),
        provenance: vec![format!(
            "Listed by {HUB_NAME}. Anyone may add an entry there; details are its claims."
        )],
        compatibility: compatibility(&refs),
        github_repository: recorded_github_repository(project),
        kind: hub.details.kind,
        developers: hub.details.developers.iter().map(|d| clean(d)).collect(),
        released: hub.details.released.as_deref().map(clean),
        tags: hub.details.tags.iter().map(|t| clean(t)).collect(),
        official_page: hub.details.official_page.clone(),
        picture_urls: hub.details.picture_urls.clone(),
        notes,
        offers: offers(&listings, hub.details.kind, |_| Offer::Hub),
        project: Some((CatalogueOrigin::Hub, project.clone())),
    }
}

/// Like [`clean`], longer and keeping line breaks.
pub(super) fn clean_long(text: &str) -> String {
    let mut out: String = text
        .chars()
        .filter(|c| *c != '\r')
        .map(|c| {
            if c == '\n' || !is_unsafe_char(c) {
                c
            } else {
                '\u{fffd}'
            }
        })
        .take(MAX_DESCRIPTION)
        .collect();
    if text.chars().count() > MAX_DESCRIPTION {
        out.push('…');
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Release {
    pub label: String,
    pub builds: Vec<String>,
}

/// Network-supplied text may carry control characters or be huge; neither is
/// ever shown raw.
pub(super) fn clean(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if is_unsafe_char(c) { '\u{fffd}' } else { c })
        .take(MAX_TEXT)
        .collect();
    if text.chars().count() > MAX_TEXT {
        out.push('…');
    }
    out
}

/// Control characters plus invisible format characters (bidi overrides and
/// isolates, zero-width marks) that can spoof how a filename or title reads.
fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

pub(super) fn from_catalogue(
    record: &LocalHomebrewRecord,
    source: &str,
    origin: CatalogueOrigin,
) -> Entry {
    let project = &record.project;
    let mut licence = rights_lines(&project.rights);
    let listings: Vec<&HomebrewArtifactListing> = record.listings.iter().collect();
    if licence.iter().all(|line| line.ends_with("unknown")) {
        // Fall back to per-build rights only when the project records none.
        for artifact in listings.iter().flat_map(|l| &l.artifacts) {
            let lines = rights_lines(&artifact.rights);
            if lines.iter().any(|line| !line.ends_with("unknown")) {
                licence = lines;
                break;
            }
        }
    }
    let github_repository = recorded_github_repository(project);
    // EmuWiz's own catalogue lists only games their developers offer free.
    let kind = match origin {
        CatalogueOrigin::BuiltIn => HomebrewKind::Free,
        _ => HomebrewKind::Unknown,
    };
    Entry {
        key: format!(
            "{source}|{}/{}",
            project.id.provider, project.id.provider_id
        ),
        title: clean(&project.title),
        summary: project.summary.as_deref().map(clean),
        source: clean(source),
        source_page_url: clean(&project.source_page_url),
        platforms: platforms(&listings),
        releases: releases(&listings),
        licence,
        provenance: record
            .observations
            .iter()
            .map(|o| {
                format!(
                    "Observed {} at {}: {}",
                    clean(&o.observed_on),
                    clean(&o.source_url),
                    clean(&o.note)
                )
            })
            .collect(),
        compatibility: compatibility(&listings),
        github_repository,
        kind,
        developers: Vec::new(),
        released: None,
        tags: Vec::new(),
        official_page: Some(project.source_page_url.clone()),
        picture_urls: Vec::new(),
        notes: Vec::new(),
        offers: offers(&record.listings, kind, |_| Offer::OpenedFile),
        project: Some((origin, project.clone())),
    }
}

pub(super) fn from_github(
    repository: &GithubRepositoryFacts,
    listings: &[HomebrewArtifactListing],
    details: &[GithubReleaseDetails],
) -> Entry {
    let refs: Vec<&HomebrewArtifactListing> = listings.iter().collect();
    let mut licence = vec![match &repository.spdx_id {
        Some(spdx) => format!(
            "Repository software licence (SPDX): {}. This says nothing about game assets, music, or permission to redistribute.",
            clean(spdx)
        ),
        None => "Repository software licence: unknown".into(),
    }];
    licence.push("Asset licence: unknown".into());
    licence.push("Redistribution: unknown".into());
    let mut releases = releases(&refs);
    for (release, detail) in releases.iter_mut().zip(details) {
        if detail.draft {
            release.label.push_str(" (draft)");
        }
    }
    Entry {
        key: format!("github/{}", repository.repository_id),
        title: clean(&repository.full_name),
        summary: None,
        source: "GitHub Releases (looked up on request)".into(),
        source_page_url: clean(&repository.html_url),
        platforms: platforms(&refs),
        releases,
        licence,
        provenance: vec![format!(
            "Metadata fetched from api.github.com for repository id {}. Identity is the repository id; names and tags can change.",
            repository.repository_id
        )],
        compatibility: compatibility(&refs),
        github_repository: Some(clean(&repository.full_name)),
        kind: HomebrewKind::Unknown,
        developers: Vec::new(),
        released: None,
        tags: Vec::new(),
        official_page: Some(repository.html_url.clone()),
        picture_urls: Vec::new(),
        notes: Vec::new(),
        offers: offers(listings, HomebrewKind::Unknown, |release| Offer::Github {
            release,
            developer: None,
        }),
        project: None,
    }
}

fn rights_lines(rights: &RightsEvidence) -> Vec<String> {
    fn fact<T>(label: &str, fact: &RightsFact<T>, show: impl Fn(&T) -> String) -> String {
        match fact {
            RightsFact::Unknown => format!("{label}: unknown"),
            RightsFact::Known { value, evidence } => {
                format!("{label}: {} (basis: {})", show(value), clean(evidence))
            }
        }
    }
    vec![
        fact("Software licence", &rights.software_licence, |v| clean(v)),
        fact("Asset licence", &rights.asset_licence, |v| clean(v)),
        fact("Redistribution", &rights.redistribution, |v| match v {
            RedistributionPermission::Permitted => "permitted".into(),
            RedistributionPermission::Prohibited => "prohibited".into(),
        }),
    ]
}

fn artifacts<'a>(listings: &[&'a HomebrewArtifactListing]) -> Vec<&'a HomebrewArtifact> {
    listings.iter().flat_map(|l| &l.artifacts).collect()
}

fn platforms(listings: &[&HomebrewArtifactListing]) -> Vec<String> {
    let set: BTreeSet<String> = artifacts(listings)
        .iter()
        .flat_map(|a| a.platform_claims.iter().map(|c| clean(&c.platform)))
        .collect();
    set.into_iter().collect()
}

fn releases(listings: &[&HomebrewArtifactListing]) -> Vec<Release> {
    listings
        .iter()
        .map(|listing| {
            let label = match &listing.release {
                None => "Unversioned (no release recorded)".to_string(),
                Some(release) => {
                    let version = release
                        .version
                        .as_deref()
                        .or(release.tag.as_deref())
                        .map(clean)
                        .unwrap_or_else(|| "version not stated".into());
                    if release.prerelease {
                        format!("{version} (pre-release)")
                    } else {
                        version
                    }
                }
            };
            Release {
                label,
                builds: listing.artifacts.iter().map(build_line).collect(),
            }
        })
        .collect()
}

fn build_line(artifact: &HomebrewArtifact) -> String {
    let size = artifact
        .size_bytes
        .map_or("size unknown".to_string(), |b| format!("{b} bytes"));
    let digest = match &artifact.provider_digest {
        Some(hash) => {
            let algorithm = match hash.algorithm {
                ArtifactChecksumAlgorithm::Sha256 => "sha256",
                #[allow(unreachable_patterns)]
                _ => "digest",
            };
            format!(
                "{algorithm} {} (provider-reported integrity only)",
                clean(&hash.value)
            )
        }
        None => "no digest recorded".into(),
    };
    let how = match artifact.acquisition.mode {
        ArtifactAcquisitionMode::DirectPermitted => "offered for direct download",
        ArtifactAcquisitionMode::BrowserRequired => "from its own page",
        ArtifactAcquisitionMode::ExternalHost => "hosted externally",
        ArtifactAcquisitionMode::Unavailable => "no longer available",
        ArtifactAcquisitionMode::Unsupported => "acquisition not supported",
    };
    format!("{} · {size} · {digest} · {how}", clean(&artifact.filename))
}

fn compatibility(listings: &[&HomebrewArtifactListing]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut notes = Vec::new();
    for claim in artifacts(listings).iter().flat_map(|a| &a.platform_claims) {
        let line = claim_note(claim);
        if seen.insert(line.clone()) {
            notes.push(line);
        }
    }
    if notes.is_empty() {
        notes.push("No platform claim recorded; compatibility is unknown.".into());
    }
    notes
}

fn claim_note(claim: &PlatformClaim) -> String {
    let basis = match &claim.evidence {
        PlatformClaimEvidence::Extension(ext) => {
            format!("guessed from file extension {} (heuristic)", clean(ext))
        }
        PlatformClaimEvidence::Filename(name) => {
            format!("guessed from filename {} (heuristic)", clean(name))
        }
        PlatformClaimEvidence::ReleaseMetadata(note) => {
            format!("release metadata: {}", clean(note))
        }
        PlatformClaimEvidence::StructuralInspection(note) => {
            format!("structural inspection: {}", clean(note))
        }
    };
    let registry = if claim.registered_platform().is_some() {
        "Blue knows this platform name"
    } else {
        "not a platform name Blue recognises"
    };
    format!(
        "{}: {registry}. Basis: {basis}. A claim, not tested compatibility.",
        clean(&claim.platform)
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Availability {
    #[default]
    All,
    DownloadHere,
    DeveloperReleases,
    InLibrary,
}

impl Availability {
    pub const ALL: [Self; 4] = [
        Self::All,
        Self::DownloadHere,
        Self::DeveloperReleases,
        Self::InLibrary,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "Everything",
            Self::DownloadHere => "Can download here",
            Self::DeveloperReleases => "Has a developer release page",
            Self::InLibrary => "Downloaded",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Filter {
    pub query: String,
    pub platform: Option<String>,
    pub kind: Option<HomebrewKind>,
    pub availability: Availability,
}

/// Text (title, developer, tags, description), exact platform claim, kind and
/// availability. Returns positions so the list can be drawn row by row.
pub(super) fn filter(
    entries: &[Entry],
    filter: &Filter,
    installed: &BTreeSet<String>,
) -> Vec<usize> {
    let query = filter.query.trim().to_lowercase();
    let has = |text: &str| text.to_lowercase().contains(&query);
    (0..entries.len())
        .filter(|&index| {
            let e = &entries[index];
            (query.is_empty()
                || has(&e.title)
                || e.developers.iter().any(|d| has(d))
                || e.tags.iter().any(|t| has(t))
                || e.summary.as_deref().is_some_and(has))
                && filter
                    .platform
                    .as_ref()
                    .is_none_or(|p| e.platforms.contains(p))
                && filter.kind.is_none_or(|kind| e.kind == kind)
                && match filter.availability {
                    Availability::All => true,
                    Availability::DownloadHere => e.can_download(),
                    Availability::DeveloperReleases => {
                        e.github_repository.is_some() && e.kind.may_be_downloaded()
                    }
                    Availability::InLibrary => installed.contains(&e.key),
                }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::homebrew_artifact::ProjectDiscoveryProvider;
    use archivefs_core::homebrew_catalogue::LocalCatalogueProvider;

    fn starter() -> Vec<Entry> {
        let provider = LocalCatalogueProvider::bundled_starter().unwrap();
        provider
            .discover_projects("")
            .unwrap()
            .iter()
            .map(|p| {
                from_catalogue(
                    provider.record(&p.id).unwrap(),
                    "Built-in starter catalogue",
                    CatalogueOrigin::BuiltIn,
                )
            })
            .collect()
    }

    #[test]
    fn starter_entries_show_platform_licence_provenance_and_unknowns() {
        let entries = starter();
        let tobu = entries
            .iter()
            .find(|e| e.title == "Tobu Tobu Girl")
            .unwrap();
        assert!(tobu.platforms.contains(&"Game Boy".to_string()));
        assert!(
            tobu.licence
                .iter()
                .any(|l| l.starts_with("Software licence: MIT"))
        );
        assert!(tobu.licence.iter().any(|l| l == "Redistribution: unknown"));
        assert!(!tobu.provenance.is_empty());
        assert!(
            tobu.compatibility
                .iter()
                .any(|c| c.contains("not tested compatibility"))
        );
        assert_eq!(
            tobu.github_repository.as_deref(),
            Some("SimonLarsen/tobutobugirl")
        );
    }

    fn hub() -> Vec<Entry> {
        archivefs_core::homebrew_hub::HubCatalogue::from_response(
            &serde_json::json!({"results": 3, "entries": [
                {"slug": "free", "title": "Free", "developer": "Ada", "platform": "NES", "typetag": "game",
                 "license": "MIT", "basepath": "database-nes", "description": "One\nTwo",
                 "tags": ["Puzzle"], "files": [{"filename": "f.nes", "default": true}], "screenshots": ["a.png"]},
                {"slug": "sold", "title": "Sold", "platform": "GBA", "typetag": "game", "commercial": true,
                 "license": "MIT", "basepath": "database-gba", "website": "https://shop.example/",
                 "files": [{"filename": "s.gba", "default": true}], "screenshots": []},
                {"slug": "repo", "title": "Repo", "platform": "GB", "typetag": "game", "basepath": "database-gb",
                 "repository": "https://github.com/dev/repo",
                 "files": [{"filename": "r.gb", "default": true}], "screenshots": []}]}),
            1,
        )
        .unwrap()
        .entries()
        .map(from_hub)
        .collect()
    }

    fn titles(entries: &[Entry], filter_by: Filter, installed: &[&str]) -> Vec<String> {
        let installed = installed.iter().map(|k| k.to_string()).collect();
        filter(entries, &filter_by, &installed)
            .into_iter()
            .map(|i| entries[i].title.clone())
            .collect()
    }

    #[test]
    fn filters_combine_text_platform_kind_and_availability() {
        let mut entries = hub();
        entries.extend(starter());
        let by = |query: &str| Filter {
            query: query.into(),
            ..Default::default()
        };
        assert_eq!(titles(&entries, by("tobu"), &[]), ["Tobu Tobu Girl"]);
        assert_eq!(titles(&entries, by("ADA"), &[]), ["Free"], "developer");
        assert_eq!(titles(&entries, by("puzz"), &[]), ["Free"], "tag");
        let mut f = by("");
        f.platform = Some("No Such Platform".into());
        assert!(titles(&entries, f, &[]).is_empty());
        let mut f = by("");
        f.kind = Some(HomebrewKind::Commercial);
        assert_eq!(titles(&entries, f, &[]), ["Sold"]);
        let mut f = by("");
        f.availability = Availability::DownloadHere;
        assert_eq!(titles(&entries, f.clone(), &[]), ["Free"]);
        f.availability = Availability::DeveloperReleases;
        assert!(titles(&entries, f.clone(), &[]).contains(&"Repo".to_string()));
        f.availability = Availability::InLibrary;
        assert_eq!(titles(&entries, f, &["homebrew-hub/sold"]), ["Sold"]);
    }

    #[test]
    fn commercial_and_uncertain_games_keep_a_reason_and_an_official_page() {
        let entries = hub();
        let of = |title: &str| entries.iter().find(|e| e.title == title).unwrap();
        assert!(of("Free").can_download());
        assert!(!of("Sold").can_download());
        assert!(of("Sold").refusal().contains("sold"));
        assert_eq!(of("Sold").page(), "https://shop.example/");
        assert!(!of("Repo").can_download());
        assert_eq!(of("Repo").page(), "https://github.com/dev/repo");
        assert_eq!(of("Free").summary.as_deref(), Some("One\nTwo"));
        for entry in starter() {
            assert!(!entry.can_download() && !entry.page().is_empty());
        }
    }

    #[test]
    fn untrusted_text_has_controls_replaced_and_is_bounded() {
        let cleaned = clean(&format!("a\u{1b}[31m{}", "x".repeat(1000)));
        assert!(!cleaned.contains('\u{1b}'));
        assert!(!clean("evil\u{202e}gba.exe").contains('\u{202e}'));
        assert!(!clean("a\u{200b}b").contains('\u{200b}'));
        assert!(cleaned.chars().count() <= MAX_TEXT + 1);
    }
}
