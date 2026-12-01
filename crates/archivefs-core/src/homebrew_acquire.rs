//! Which homebrew files EmuWiz may download, and downloading one of them.
//!
//! EmuWiz fetches a file for the person's own use, as their browser would; it
//! does not host or pass on anything, so no redistribution right is needed.
//! What is needed is somebody entitled to offer the file openly offering it:
//!
//! - the developer's own published GitHub release, from the repository recorded
//!   for that game and shown to be theirs ([`DeveloperRelease`]); or
//! - a Homebrew Hub copy whose recorded licence lets the Hub offer it. Anyone
//!   may add a Hub entry, so being listed there is not enough by itself.
//!
//! A sold game, a modified game, stated terms EmuWiz does not recognise, a
//! repository nobody vouched for, or a catalogue file the person opened all
//! end at a link to the official page. Nothing signs in, pays or works around
//! a restriction.
//!
//! An [`ApprovedDownload`] can only be made by [`decide`], so nothing can be
//! transported without passing it. Transport, size limits, redirects and
//! address checks are the existing mod download policy and transport.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::homebrew_artifact::{
    ArtifactAcquisitionMode, ArtifactChecksum, CommercialStatus, HomebrewArtifact,
    HomebrewArtifactListing, HomebrewProject, RightsFact, SourceAvailability,
};
use crate::homebrew_github::{GITHUB_PROVIDER_ID, GithubRepositoryFacts, GithubRepositoryRef};
use crate::homebrew_hub::{HUB_HOST, HUB_NAME, HUB_PROVIDER_ID};
use crate::mod_download_policy::{
    ModDownloadPolicyInput, ModRedirectPolicy, evaluate_mod_download_policy,
};
use crate::mod_download_transport::{
    MAX_REDIRECTS, ModDownloadBackend, ModDownloadFailure, ModDownloadRequest, ModDownloadResult,
    download_mod_payload,
};

/// Larger than any GB, GBC, GBA or NES cartridge.
pub const MAX_ROM_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PICTURE_BYTES: u64 = 8 * 1024 * 1024;

/// How a title is offered, from what its provider records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HomebrewKind {
    /// Listed as a game and not as sold. Whether a file of it is offered for
    /// download is [`decide`]'s question, not this one's.
    Free,
    /// A playable sample of a game.
    GameDemo,
    /// A technical or artistic showcase ("demoscene") rather than a game.
    Showcase,
    /// Sold by its developer.
    Commercial,
    /// A utility or music program.
    Tool,
    /// A change to somebody else's game.
    Modification,
    /// The provider does not say.
    Unknown,
}

impl HomebrewKind {
    pub const ALL: [Self; 7] = [
        Self::Free,
        Self::GameDemo,
        Self::Showcase,
        Self::Commercial,
        Self::Tool,
        Self::Modification,
        Self::Unknown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Free => "Free game",
            Self::GameDemo => "Game demo",
            Self::Showcase => "Tech or art demo",
            Self::Commercial => "Commercial game",
            Self::Tool => "Tool or music",
            Self::Modification => "Modified game",
            Self::Unknown => "Not stated",
        }
    }

    pub fn may_be_downloaded(self) -> bool {
        !matches!(self, Self::Commercial | Self::Modification | Self::Unknown)
    }
}

/// The licences that let anyone keep a copy, written the ways providers write
/// them. `A / B` is recognised only when every part is.
pub fn recognised_licence(text: &str) -> Option<String> {
    const FAMILIES: &[&str] = &[
        "MIT",
        "ISC",
        "ZLIB",
        "0BSD",
        "UNLICENSE",
        "FSFAP",
        "WTFPL",
        "BSD-2-CLAUSE",
        "BSD-3-CLAUSE",
        "APACHE-2.0",
        "MPL-2.0",
        "GPL-2.0",
        "GPL-3.0",
        "LGPL-2.1",
        "LGPL-3.0",
        "AGPL-3.0",
        "CC0-1.0",
        "CC-BY",
        "CC-BY-SA",
        "CC-BY-NC",
        "CC-BY-NC-SA",
        "CC-BY-ND",
        "CC-BY-NC-ND",
        "BSL-1.0",
        "ARTISTIC-2.0",
    ];
    // "MIT (Code) / CC-BY-4.0 (Assets)" says what each covers. Anything else in
    // brackets may be a condition, and is not skipped.
    const SCOPES: &[&str] = &[
        "code",
        "source",
        "source code",
        "asset",
        "assets",
        "art",
        "artwork",
        "graphics",
        "music",
        "sound",
        "audio",
        "media",
    ];
    let part_known = |part: &str| {
        let part = part.trim();
        let part = match part.split_once('(') {
            None => part,
            Some((name, rest)) => match rest.strip_suffix(')') {
                Some(scope) if SCOPES.contains(&scope.trim().to_ascii_lowercase().as_str()) => {
                    name.trim()
                }
                _ => return false,
            },
        };
        let mut name = part.to_ascii_uppercase().replace([' ', '_'], "-");
        for suffix in ["-OR-LATER", "-ONLY"] {
            if let Some(stem) = name.strip_suffix(suffix) {
                name = stem.into();
            }
        }
        if let Some(stem) = name
            .strip_prefix("CC-")
            .and_then(|rest| rest.rsplit_once('-'))
            .filter(|(_, version)| {
                version.contains('.') && version.chars().all(|c| c.is_ascii_digit() || c == '.')
            })
            .map(|(stem, _)| format!("CC-{stem}"))
        {
            name = stem;
        }
        if name == "CC0" {
            name = "CC0-1.0".into();
        }
        if name.starts_with("WTFPL") && name[5..].chars().all(|c| !c.is_alphabetic()) {
            name = "WTFPL".into();
        }
        FAMILIES.contains(&name.as_str())
    };
    let trimmed = text.trim();
    (!trimmed.is_empty() && trimmed.split('/').all(part_known)).then(|| trimmed.to_string())
}

/// A download [`decide`] has allowed. Fields are private so it cannot be made
/// or altered anywhere else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedDownload {
    provider: String,
    url: String,
    filename: String,
    page: String,
    licence: String,
    basis: String,
    size: Option<u64>,
    expected: Option<ArtifactChecksum>,
    platform: String,
}

impl ApprovedDownload {
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn filename(&self) -> &str {
        &self.filename
    }
    pub fn page(&self) -> &str {
        &self.page
    }
    pub fn licence(&self) -> &str {
        &self.licence
    }
    pub fn basis(&self) -> &str {
        &self.basis
    }
    pub fn provider(&self) -> &str {
        &self.provider
    }
    pub fn size(&self) -> Option<u64> {
        self.size
    }
    /// The provider's claim; the file's own header decides at import.
    pub fn platform(&self) -> &str {
        &self.platform
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allowed(Box<ApprovedDownload>),
    /// Not downloaded by EmuWiz, and why, in words for the person.
    OfficialPage(String),
}

/// Where a project's record was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogueOrigin {
    Hub,
    /// The catalogue inside EmuWiz.
    BuiltIn,
    /// A file the person opened: its claims are never permission.
    OpenedFile,
}

/// The GitHub `owner/repository` a project's own record names as its source.
pub fn recorded_github_repository(project: &HomebrewProject) -> Option<String> {
    let mut urls = vec![project.source_page_url.as_str()];
    if let RightsFact::Known {
        value: SourceAvailability::Available {
            source_url: Some(url),
        },
        ..
    } = &project.rights.source_availability
    {
        urls.push(url);
    }
    urls.into_iter().find_map(github_repository_from_url)
}

/// `https://github.com/owner/repo[/...]` only; anything else is not offered.
pub fn github_repository_from_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://github.com/")?;
    let mut parts = rest.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    // GitHub's own non-repository top-level paths.
    const RESERVED: &[&str] = &[
        "orgs",
        "topics",
        "sponsors",
        "settings",
        "marketplace",
        "features",
        "collections",
        "explore",
        "search",
        "users",
        "apps",
        "login",
        "about",
    ];
    if RESERVED.contains(&owner.to_ascii_lowercase().as_str()) {
        return None;
    }
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let candidate = format!("{owner}/{repo}");
    GithubRepositoryRef::parse(&candidate)
        .ok()
        .map(|_| candidate)
}

/// Whether a file calls itself a demo. "Not a demo" does not.
pub fn says_demo(text: &str) -> bool {
    let text = text.to_lowercase();
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    words.contains(&"demo")
        && !words
            .iter()
            .any(|word| matches!(*word, "not" | "no" | "non" | "full"))
}

fn known(fact: &RightsFact<String>) -> Option<&str> {
    match fact {
        RightsFact::Known { value, .. } => Some(value),
        RightsFact::Unknown => None,
    }
}

/// Proof that a repository GitHub answered for is the one a catalogue records
/// for a game, and whose it is. Made only by [`DeveloperRelease::verify`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeveloperRelease {
    restricted: bool,
    basis: String,
}

impl DeveloperRelease {
    /// `credited` is who the catalogue says made the game. Anyone may add a
    /// Hub entry, so there the repository must also belong to a credited
    /// developer, or carry a recognised licence.
    pub fn verify(
        origin: CatalogueOrigin,
        project: &HomebrewProject,
        credited: &[String],
        answered: &GithubRepositoryFacts,
    ) -> Option<Self> {
        if origin == CatalogueOrigin::OpenedFile
            || !recorded_github_repository(project)?.eq_ignore_ascii_case(&answered.full_name)
        {
            return None;
        }
        let plain = |text: &str| -> String {
            text.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        };
        let owner = plain(answered.full_name.split('/').next()?);
        let theirs = origin == CatalogueOrigin::BuiltIn
            || owner.len() > 2
                && credited.iter().any(|name| {
                    plain(name) == owner
                        || name
                            .split(['(', ')', ',', '/', '&'])
                            .any(|part| plain(part) == owner)
                });
        let stated = [
            known(&project.rights.software_licence),
            known(&project.rights.asset_licence),
        ];
        let licence = answered
            .spdx_id
            .as_deref()
            .or(stated[0])
            .and_then(recognised_licence);
        let basis = match licence {
            _ if theirs => "The developer's own published release on GitHub".into(),
            Some(licence) => format!(
                "A published release of the game's recorded GitHub repository, under {licence}"
            ),
            None => return None,
        };
        Some(Self {
            restricted: answered.own_terms
                || stated
                    .into_iter()
                    .flatten()
                    .any(|text| recognised_licence(text).is_none()),
            basis,
        })
    }
}

/// Who is offering a file.
#[derive(Clone, Copy, Debug)]
pub enum Offer<'a> {
    Hub,
    /// A release on GitHub, with proof it is the developer's, if there is any.
    Github {
        release: &'a HomebrewArtifactListing,
        developer: Option<&'a DeveloperRelease>,
    },
    OpenedFile,
}

/// Decides one file.
pub fn decide(offer: Offer<'_>, kind: HomebrewKind, artifact: &HomebrewArtifact) -> Decision {
    let no = |reason: &str| Decision::OfficialPage(reason.into());
    let sold = kind == HomebrewKind::Commercial
        || matches!(
            artifact.rights.commercial_status,
            RightsFact::Known {
                value: CommercialStatus::Commercial,
                ..
            }
        );
    match kind {
        HomebrewKind::Modification => {
            return no("This changes somebody else's game, so EmuWiz does not download it.");
        }
        HomebrewKind::Unknown => {
            return no(
                "EmuWiz does not know whether this is offered free. See the developer's page.",
            );
        }
        // Each file of a sold game stands for itself.
        _ if sold && !says_demo(&artifact.filename) => {
            return no("This game is sold by its developer. Get it from their page.");
        }
        _ => {}
    }
    let licence = known(&artifact.rights.software_licence);
    if [licence, known(&artifact.rights.asset_licence)]
        .into_iter()
        .flatten()
        .any(|text| recognised_licence(text).is_none())
    {
        return no("Its stated licence is not one EmuWiz recognises. See the developer's page.");
    }
    let Some(url) = artifact.acquisition.link_url.clone() else {
        return no("No direct file is listed. See the developer's page.");
    };
    let on_host = |host: &str| {
        url.strip_prefix("https://")
            .and_then(|rest| rest.strip_prefix(host))
            .is_some_and(|path| path.starts_with('/'))
    };
    let (provider, basis) = match offer {
        Offer::OpenedFile => {
            return no(
                "This comes from a catalogue file. What a file says about itself is not permission to download.",
            );
        }
        Offer::Hub => {
            let Some(licence) = licence else {
                return no(
                    "Homebrew Hub does not record that its developer offers this file. See the developer's page.",
                );
            };
            if !on_host(HUB_HOST)
                || artifact.acquisition.mode != ArtifactAcquisitionMode::DirectPermitted
            {
                return no("Homebrew Hub does not offer this file for direct download.");
            }
            (
                HUB_PROVIDER_ID,
                format!("{HUB_NAME} offers it under its recorded licence, {licence}"),
            )
        }
        Offer::Github { release, developer } => {
            let Some(developer) = developer else {
                return no(
                    "EmuWiz cannot tell that this repository belongs to the game's developer. See its page.",
                );
            };
            if developer.restricted {
                return no("The developer states terms of their own. Read them on their page.");
            }
            let published = release.release.as_ref().is_some_and(|r| !r.prerelease)
                && release
                    .artifacts
                    .iter()
                    .any(|a| a.provider_asset_id == artifact.provider_asset_id);
            if !published || !on_host("github.com") || !url.contains("/releases/download/") {
                return no(
                    "This is not a file from a published release. See the developer's page.",
                );
            }
            (GITHUB_PROVIDER_ID, developer.basis.clone())
        }
    };
    let Some(platform) = artifact
        .platform_claims
        .iter()
        .map(|claim| claim.platform.as_str())
        .find(|platform| crate::homebrew_library::supported_platform(platform))
    else {
        return no(
            "EmuWiz cannot yet check and add this kind of file. Download it from the developer's page.",
        );
    };
    Decision::Allowed(Box::new(ApprovedDownload {
        provider: provider.into(),
        url,
        filename: artifact.filename.clone(),
        page: artifact.acquisition.source_page_url.clone(),
        licence: licence.unwrap_or("none stated").into(),
        basis,
        size: artifact.size_bytes,
        // Only SHA-256 is enforced by the transport; a weaker provider digest
        // is not turned into a blocker or a guarantee.
        expected: artifact.provider_digest.clone().filter(|digest| {
            digest.algorithm == crate::homebrew_artifact::ArtifactChecksumAlgorithm::Sha256
        }),
        platform: platform.into(),
    }))
}

/// Streams one approved file into EmuWiz's own download folder.
pub fn download(
    approved: &ApprovedDownload,
    backend: &dyn ModDownloadBackend,
    folder: &Path,
) -> Result<ModDownloadResult, String> {
    std::fs::create_dir_all(folder)
        .map_err(|e| format!("Could not make the download folder: {e}"))?;
    let policy_input = ModDownloadPolicyInput {
        provider: approved.provider.clone(),
        provider_source_page_url: Some(approved.page.clone()),
        payload_url: approved.url.clone(),
        redirects: Vec::new(),
        declared_size: approved.size,
        content_length: None,
        hard_size_limit: MAX_ROM_BYTES,
        expected_hash: approved.expected.clone(),
        payload_filename: Some(approved.filename.clone()),
        // GitHub serves release files from its own storage host.
        redirect_policy: if approved.provider == GITHUB_PROVIDER_ID {
            ModRedirectPolicy::AllowHttpsHostChange
        } else {
            ModRedirectPolicy::HttpsOnly
        },
        max_redirects: MAX_REDIRECTS,
        allow_http_with_review: false,
    };
    let policy_result = evaluate_mod_download_policy(&policy_input);
    let result = download_mod_payload(
        &ModDownloadRequest {
            policy_input,
            policy_result,
            // The person pressed Download on this exact file.
            review_confirmed: true,
            staging_root: folder.to_path_buf(),
            cache_root: folder.to_path_buf(),
        },
        backend,
    )
    .map_err(|error| download_error(&error))?;
    if let Some(declared) = approved.size
        && declared != result.size_bytes
    {
        let _ = std::fs::remove_file(&result.path);
        return Err(format!(
            "The file is {} bytes but its page says {declared}. It was not kept.",
            result.size_bytes
        ));
    }
    Ok(result)
}

fn download_error(error: &ModDownloadFailure) -> String {
    match error {
        ModDownloadFailure::HttpStatus(404) => {
            "The file is no longer at its recorded address.".into()
        }
        ModDownloadFailure::HttpStatus(status) => format!("The site answered with HTTP {status}."),
        ModDownloadFailure::Timeout => "The download timed out.".into(),
        ModDownloadFailure::HashMismatch { .. } => {
            "The file does not match its published checksum. It was not kept.".into()
        }
        other => format!("The download failed: {other}"),
    }
}

/// One bounded picture from the Hub. Redirects are not followed.
pub fn fetch_picture(backend: &dyn ModDownloadBackend, url: &str) -> Result<Vec<u8>, String> {
    if !url.starts_with(&format!("https://{HUB_HOST}/static/")) {
        return Err("This picture is not on Homebrew Hub.".into());
    }
    let response = backend.get(url).map_err(|e| download_error(&e))?;
    if response.status != 200 {
        return Err(format!("The site answered with HTTP {}.", response.status));
    }
    let mut bytes = Vec::new();
    response
        .body
        .take(MAX_PICTURE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("The picture could not be read: {e}"))?;
    if bytes.len() as u64 > MAX_PICTURE_BYTES {
        return Err("The picture is too large.".into());
    }
    picture_extension(&bytes).ok_or("The file is not a picture EmuWiz can show.")?;
    Ok(bytes)
}

/// From the file's own first bytes, never its name.
pub fn picture_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}

/// [`fetch_picture`] through a saved copy under `folder`, named by its address.
pub fn saved_picture(
    backend: &dyn ModDownloadBackend,
    folder: &Path,
    url: &str,
) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};
    let name: String = Sha256::digest(url.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = folder.join(name);
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return Ok(path);
    }
    let bytes = fetch_picture(backend, url)?;
    crate::homebrew_library::write_atomic(&path, &bytes)
        .map_err(|e| format!("The picture could not be saved: {e}"))?;
    Ok(path)
}

#[cfg(test)]
#[path = "homebrew_acquire/tests.rs"]
mod tests;
