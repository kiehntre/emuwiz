//! Which homebrew files EmuWiz may download, and downloading one of them.
//!
//! EmuWiz fetches a file for the person's own use, as their browser would; it
//! does not host or pass on anything, so no redistribution right is needed.
//! What is needed is the developer openly offering it, shown by something other
//! than a catalogue anyone can add to. So a file is downloaded only when it is
//! in a published release of a repository in [`crate::homebrew_trusted`], a
//! short list checked by hand, and GitHub still answers with that repository.
//!
//! Every other game ends at a link to its official page: sold, modified or
//! uncertain ones, Homebrew Hub's copies, repositories nobody checked, and
//! whatever a catalogue file the person opened says. Nothing signs in, pays or
//! works around a restriction.
//!
//! An [`ApprovedDownload`] can only be made by [`decide`], so nothing can be
//! transported without passing it. Transport, size limits, redirects and
//! address checks are the existing mod download policy and transport.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::homebrew_artifact::{
    ArtifactChecksum, HomebrewArtifact, HomebrewArtifactListing, HomebrewProject,
    HomebrewProjectId, RightsFact, SourceAvailability,
};
use crate::homebrew_github::{GITHUB_PROVIDER_ID, GithubRepositoryFacts, GithubRepositoryRef};
use crate::homebrew_hub::HUB_HOST;
use crate::homebrew_trusted::{TrustedSource, trusted_source};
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

    /// Why no file of this kind is downloaded.
    pub fn refusal(self) -> Option<&'static str> {
        match self {
            Self::Commercial => Some("This game is sold by its developer. Get it from their page."),
            Self::Modification => {
                Some("This changes somebody else's game, so EmuWiz does not download it.")
            }
            Self::Unknown => {
                Some("EmuWiz does not know whether this is offered free. See the developer's page.")
            }
            Self::Free | Self::GameDemo | Self::Showcase | Self::Tool => None,
        }
    }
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
    evidence: String,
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
    /// The page that shows the developer offers it.
    pub fn evidence(&self) -> &str {
        &self.evidence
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

pub const NOT_CHECKED: &str = "EmuWiz has not checked where its developer offers this game, so it links to the official page instead.";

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

/// Proof that GitHub answered with the repository checked for a game. Made only
/// by [`DeveloperRelease::verify`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeveloperRelease {
    source: &'static TrustedSource,
}

impl DeveloperRelease {
    pub fn verify(
        origin: CatalogueOrigin,
        project: &HomebrewProjectId,
        answered: &GithubRepositoryFacts,
    ) -> Option<Self> {
        if origin == CatalogueOrigin::OpenedFile || answered.fork || answered.own_terms {
            return None;
        }
        trusted_source(project)
            .filter(|source| {
                source.repository_id == answered.repository_id
                    && source.repository.eq_ignore_ascii_case(&answered.full_name)
                    && source.licence == answered.spdx_id.as_deref()
            })
            .map(|source| Self { source })
    }
}

/// Decides one file of a release. `developer` is the proof, if there is any.
pub fn decide(
    developer: Option<&DeveloperRelease>,
    kind: HomebrewKind,
    release: &HomebrewArtifactListing,
    artifact: &HomebrewArtifact,
) -> Decision {
    let no = |reason: &str| Decision::OfficialPage(reason.into());
    if let Some(reason) = kind.refusal() {
        return no(reason);
    }
    let Some(DeveloperRelease { source }) = developer else {
        return no(
            "This repository is not as it was when EmuWiz checked it, or was never checked. See the official page.",
        );
    };
    let Some(url) = artifact.acquisition.link_url.clone() else {
        return no("No direct file is listed. See the developer's page.");
    };
    let published = release.release.as_ref().is_some_and(|r| !r.prerelease)
        && release
            .artifacts
            .iter()
            .any(|a| a.provider_asset_id == artifact.provider_asset_id);
    // The stable public address only: nothing signed, and no sign-in.
    let plain = crate::mod_download_transport::without_secrets(&url) == url;
    let theirs = plain
        && url
            .to_ascii_lowercase()
            .strip_prefix("https://github.com/")
            .and_then(|rest| rest.strip_prefix(&source.repository.to_ascii_lowercase()))
            .is_some_and(|rest| rest.starts_with("/releases/download/"));
    if !published || !theirs {
        return no("This is not a file from a published release. See the developer's page.");
    }
    if !crate::homebrew_library::direct_rom_file(&artifact.filename) {
        return no(
            "This file is packed in an archive EmuWiz does not unpack. Download it from the developer's page.",
        );
    }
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
        provider: GITHUB_PROVIDER_ID.into(),
        url,
        filename: artifact.filename.clone(),
        page: artifact.acquisition.source_page_url.clone(),
        licence: source.licence.unwrap_or("see the developer's page").into(),
        basis: format!(
            "The developer's own release. {} (checked {})",
            source.evidence_says, source.checked_on
        ),
        evidence: source.evidence.into(),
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
        redirect_policy: ModRedirectPolicy::AllowHttpsHostChange,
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
