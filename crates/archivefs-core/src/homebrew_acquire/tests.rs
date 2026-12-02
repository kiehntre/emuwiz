use super::*;
use crate::homebrew_artifact::{
    ArtifactAcquisition, ArtifactAcquisitionMode, ArtifactChecksumAlgorithm, HomebrewProviderId,
    HomebrewRelease, PlatformClaim, PlatformClaimEvidence, RightsEvidence,
};
use crate::mod_download_transport::ModDownloadResponse;
use std::io::Cursor;

const URL: &str = "https://github.com/mdsteele/annalog/releases/download/v1/a.nes";

fn artifact() -> HomebrewArtifact {
    HomebrewArtifact {
        provider_asset_id: "a".into(),
        filename: "a.nes".into(),
        size_bytes: None,
        acquisition: ArtifactAcquisition {
            source_page_url: "https://github.com/mdsteele/annalog/releases/tag/v1".into(),
            link_url: Some(URL.into()),
            mode: ArtifactAcquisitionMode::BrowserRequired,
        },
        provider_digest: None,
        platform_claims: vec![PlatformClaim {
            platform: "NES".into(),
            evidence: PlatformClaimEvidence::Extension("nes".into()),
        }],
        rights: RightsEvidence::default(),
    }
}

fn id(provider: &str, id: &str) -> HomebrewProjectId {
    HomebrewProjectId {
        provider: HomebrewProviderId::new(provider).unwrap(),
        provider_id: id.into(),
    }
}

fn facts() -> GithubRepositoryFacts {
    GithubRepositoryFacts {
        repository_id: 443542548,
        full_name: "MDSteele/annalog".into(),
        html_url: "https://github.com/mdsteele/annalog".into(),
        spdx_id: Some("GPL-3.0".into()),
        own_terms: false,
        fork: false,
    }
}

fn decision(
    developer: Option<&DeveloperRelease>,
    kind: HomebrewKind,
    prerelease: bool,
    artifact: &HomebrewArtifact,
) -> Decision {
    let listing = HomebrewArtifactListing {
        project: id("github-releases", "1"),
        release: Some(HomebrewRelease {
            prerelease,
            ..Default::default()
        }),
        artifacts: vec![artifact.clone()],
    };
    decide(developer, kind, &listing, artifact)
}

fn verified() -> DeveloperRelease {
    DeveloperRelease::verify(
        CatalogueOrigin::Hub,
        &id("homebrew-hub", "annalog"),
        &facts(),
    )
    .unwrap()
}

#[test]
fn only_the_checked_repository_as_it_was_checked_is_the_developers() {
    let annalog = id("homebrew-hub", "annalog");
    let verify = |edit: fn(&mut GithubRepositoryFacts)| {
        let mut answered = facts();
        edit(&mut answered);
        DeveloperRelease::verify(CatalogueOrigin::Hub, &annalog, &answered).is_some()
    };
    assert!(verify(|_| {}));
    assert!(!verify(|f| f.fork = true), "a fork");
    assert!(!verify(|f| f.own_terms = true), "terms nobody read");
    assert!(!verify(|f| f.spdx_id = None), "the licence changed");
    assert!(!verify(|f| f.repository_id = 1), "the name was taken over");
    assert!(!verify(|f| f.full_name = "mirror/annalog".into()));
    let with = |origin, project| DeveloperRelease::verify(origin, &project, &facts()).is_some();
    assert!(
        !with(CatalogueOrigin::OpenedFile, annalog),
        "a file may call itself anything"
    );
    assert!(
        !with(CatalogueOrigin::Hub, id("homebrew-hub", "other")),
        "another entry that names this repository"
    );
}

#[test]
fn only_a_published_file_of_a_free_checked_game_is_allowed() {
    use HomebrewKind::*;
    let theirs = verified();
    let allowed = |developer, kind, prerelease, artifact: &HomebrewArtifact| {
        matches!(
            decision(developer, kind, prerelease, artifact),
            Decision::Allowed(_)
        )
    };
    for kind in HomebrewKind::ALL {
        let expected = !matches!(kind, Commercial | Modification | Unknown);
        assert_eq!(allowed(Some(&theirs), kind, false, &artifact()), expected);
        assert!(
            !allowed(None, kind, false, &artifact()),
            "nobody checked it"
        );
    }
    assert!(
        !allowed(Some(&theirs), Free, true, &artifact()),
        "a pre-release"
    );
    let change = |edit: fn(&mut HomebrewArtifact)| {
        let mut a = artifact();
        edit(&mut a);
        allowed(Some(&theirs), Free, false, &a)
    };
    for elsewhere in [
        "https://github.com/mdsteele/annalog/raw/main/a.nes",
        "https://github.com/mdsteele/annalog-mirror/releases/download/v1/a.nes",
        "https://github.com/someone/annalog/releases/download/v1/a.nes",
        "https://github.com.evil.example/mdsteele/annalog/releases/download/v1/a.nes",
        "http://github.com/mdsteele/annalog/releases/download/v1/a.nes",
        "https://github.com/mdsteele/annalog/releases/download/v1/a.nes?x=1",
        "https://github.com/mdsteele/annalog/releases/download/v1/a.nes#x",
    ] {
        let mut a = artifact();
        a.acquisition.link_url = Some(elsewhere.into());
        assert!(!allowed(Some(&theirs), Free, false, &a), "{elsewhere}");
    }
    assert!(!change(|a| a.acquisition.link_url = None));
    assert!(!change(
        |a| a.platform_claims[0].platform = "PlayStation".into()
    ));
    assert!(!change(|a| a.platform_claims.clear()));
    // Only a file EmuWiz can check as it is: an archive would be downloaded
    // and then thrown away.
    for packed in ["a.nes.zip", "a.zip", "a.7z", "a.nes.tar.gz", ".nes"] {
        let mut a = artifact();
        a.filename = packed.into();
        assert!(!allowed(Some(&theirs), Free, false, &a), "{packed}");
    }
    for direct in ["a.NES", "b.gb", "c.gbc", "d.gba"] {
        let mut a = artifact();
        a.filename = direct.into();
        assert!(allowed(Some(&theirs), Free, false, &a), "{direct}");
    }
    let Decision::Allowed(approved) = decision(Some(&theirs), Free, false, &artifact()) else {
        panic!()
    };
    assert_eq!(approved.evidence(), "https://mdsteele.games/annalog/");
}

#[test]
fn only_ordinary_repository_addresses_are_read() {
    assert_eq!(
        github_repository_from_url("https://github.com/o/r/tree/main").as_deref(),
        Some("o/r")
    );
    for bad in [
        "https://github.com/topics/x",
        "http://github.com/o/r",
        "https://gitlab.com/o/r",
    ] {
        assert_eq!(github_repository_from_url(bad), None);
    }
}

struct Serve {
    status: u16,
    body: Vec<u8>,
    location: Option<String>,
}
impl ModDownloadBackend for Serve {
    fn get(&self, _url: &str) -> Result<ModDownloadResponse, ModDownloadFailure> {
        Ok(ModDownloadResponse {
            status: self.status,
            content_length: Some(self.body.len() as u64),
            location: self.location.clone(),
            body: Box::new(Cursor::new(self.body.clone())),
        })
    }
}

fn approved(artifact: &HomebrewArtifact) -> ApprovedDownload {
    match decision(Some(&verified()), HomebrewKind::Free, false, artifact) {
        Decision::Allowed(approved) => *approved,
        Decision::OfficialPage(reason) => panic!("{reason}"),
    }
}

#[test]
fn a_download_that_is_not_what_was_published_is_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let serve = |status, location| Serve {
        status,
        body: b"rom".to_vec(),
        location,
    };
    let ok = download(&approved(&artifact()), &serve(200, None), dir.path()).unwrap();
    assert_eq!(ok.size_bytes, 3);
    std::fs::remove_file(&ok.path).unwrap();

    let mut wrong_size = artifact();
    wrong_size.size_bytes = Some(4);
    assert!(download(&approved(&wrong_size), &serve(200, None), dir.path()).is_err());
    let mut wrong_hash = artifact();
    wrong_hash.provider_digest = Some(ArtifactChecksum {
        algorithm: ArtifactChecksumAlgorithm::Sha256,
        value: "0".repeat(64),
    });
    assert!(download(&approved(&wrong_hash), &serve(200, None), dir.path()).is_err());
    assert!(download(&approved(&artifact()), &serve(404, None), dir.path()).is_err());
    assert!(
        download(
            &approved(&artifact()),
            &serve(302, Some("http://elsewhere.example/a.nes".into())),
            dir.path()
        )
        .is_err(),
        "never over an open connection"
    );
    let left: Vec<_> = walk(dir.path());
    assert!(left.is_empty(), "{left:?}");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .flat_map(|e| {
            if e.path().is_dir() {
                walk(&e.path())
            } else {
                vec![e.path()]
            }
        })
        .collect()
}

#[test]
fn pictures_come_only_from_the_hub_and_must_be_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let url = "https://hh3.gbdev.io/static/database-gb/entries/a/a.png";
    let png = Serve {
        status: 200,
        body: b"\x89PNG\r\n\x1a\nrest".to_vec(),
        location: None,
    };
    let saved = saved_picture(&png, dir.path(), url).unwrap();
    assert!(saved.is_file());
    let offline = Serve {
        status: 500,
        body: vec![],
        location: None,
    };
    assert_eq!(saved_picture(&offline, dir.path(), url).unwrap(), saved);
    assert!(fetch_picture(&png, "https://example.org/a.png").is_err());
    let html = Serve {
        status: 200,
        body: b"<html>".to_vec(),
        location: None,
    };
    assert!(fetch_picture(&html, url).is_err());
}
