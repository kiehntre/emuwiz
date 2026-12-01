use super::*;
use crate::homebrew_artifact::{
    ArtifactAcquisition, ArtifactChecksumAlgorithm, PlatformClaim, PlatformClaimEvidence,
    RightsEvidence,
};
use crate::mod_download_transport::ModDownloadResponse;
use std::io::Cursor;

fn known<T>(value: T) -> RightsFact<T> {
    RightsFact::Known {
        value,
        evidence: "test".into(),
    }
}

fn artifact() -> HomebrewArtifact {
    HomebrewArtifact {
        provider_asset_id: "a".into(),
        filename: "a.gb".into(),
        size_bytes: None,
        acquisition: ArtifactAcquisition {
            source_page_url: "https://hh.gbdev.io/game/a".into(),
            link_url: Some("https://hh3.gbdev.io/static/database-gb/entries/a/a.gb".into()),
            mode: ArtifactAcquisitionMode::DirectPermitted,
        },
        provider_digest: None,
        platform_claims: vec![PlatformClaim {
            platform: "Game Boy".into(),
            evidence: PlatformClaimEvidence::Extension("gb".into()),
        }],
        rights: RightsEvidence {
            software_licence: known("MIT".into()),
            ..Default::default()
        },
    }
}

fn allowed(offer: Offer, kind: HomebrewKind, artifact: &HomebrewArtifact) -> bool {
    matches!(decide(offer, kind, artifact), Decision::Allowed(_))
}

#[test]
fn licences_are_recognised_as_providers_write_them() {
    for yes in [
        "MIT",
        "Zlib",
        "ZLib",
        "GPL-3.0",
        "GPL-3.0-only",
        "GPL-2.0-or-later",
        "MPL-2.0",
        "CC-BY-4.0",
        "CC-BY-SA 4.0",
        "CC-BY-NC-SA",
        "CC-BY-NC-ND-4.0",
        "CC0-1.0",
        "0BSD",
        "WTFPL-2.0",
        "WTFPL",
        "FSFAP",
        "Unlicense",
        "Apache-2.0",
        "MIT / CC-BY-4.0 (Assets)",
    ] {
        assert!(recognised_licence(yes).is_some(), "{yes}");
    }
    for no in [
        "",
        " ",
        "CC-BY ish",
        "Beta Cat",
        "Proprietary",
        "MIT / All rights reserved",
        "NOASSERTION",
        "Other",
        "CC-",
        "MITX",
        "Free for personal use",
        "MIT (source only, ROM may not be redistributed)",
        "CC-BY-NC (do not download)",
        "MIT (Code",
    ] {
        assert!(recognised_licence(no).is_none(), "{no}");
    }
}

#[test]
fn only_a_licensed_unsold_file_from_a_known_provider_is_allowed() {
    use HomebrewKind::*;
    assert!(allowed(Offer::Hub, Free, &artifact()));
    assert!(allowed(Offer::Hub, GameDemo, &artifact()));
    assert!(!allowed(Offer::Hub, Commercial, &artifact()));
    let mut sold = artifact();
    sold.rights.commercial_status = known(CommercialStatus::Commercial);
    for kind in [Free, GameDemo, Commercial] {
        assert!(!allowed(Offer::Hub, kind, &sold));
        sold.filename = "game_full_demo.gb".into();
        assert!(!allowed(Offer::Hub, kind, &sold));
        sold.filename = "game_demo.gb".into();
        assert!(
            allowed(Offer::Hub, kind, &sold),
            "only the file that is a demo"
        );
        sold.filename = "game.gb".into();
    }
    assert!(!says_demo("not a demo") && !says_demo("democracy"));
    assert!(!allowed(Offer::Hub, Modification, &artifact()));
    assert!(
        !allowed(Offer::OpenedFile, Free, &artifact()),
        "a catalogue file's own claim is not permission"
    );
    let change = |edit: fn(&mut HomebrewArtifact)| {
        let mut a = artifact();
        edit(&mut a);
        allowed(Offer::Hub, Free, &a)
    };
    assert!(!change(|a| a.rights.software_licence = RightsFact::Unknown));
    assert!(!change(
        |a| a.rights.software_licence = known("Beta Cat".into())
    ));
    assert!(!change(
        |a| a.rights.asset_licence = known("All rights reserved".into())
    ));
    assert!(!change(
        |a| a.rights.commercial_status = known(CommercialStatus::Commercial)
    ));
    assert!(!change(|a| a.acquisition.link_url = None));
    assert!(!change(
        |a| a.acquisition.mode = ArtifactAcquisitionMode::BrowserRequired
    ));
    assert!(!change(
        |a| a.acquisition.link_url = Some("https://hh3.gbdev.io.evil.example/a.gb".into())
    ));
    assert!(!change(
        |a| a.platform_claims[0].platform = "PlayStation".into()
    ));
    assert!(!change(|a| a.platform_claims.clear()));
    // Saying "permitted" does not stand in for a licence.
    assert!(!change(|a| {
        a.rights.software_licence = RightsFact::Unknown;
        a.rights.redistribution =
            known(crate::homebrew_artifact::RedistributionPermission::Permitted);
    }));
}

fn project(repository: &str) -> HomebrewProject {
    HomebrewProject {
        id: crate::homebrew_artifact::HomebrewProjectId {
            provider: crate::homebrew_artifact::HomebrewProviderId::new("homebrew-hub").unwrap(),
            provider_id: "a".into(),
        },
        title: "A".into(),
        summary: None,
        source_page_url: "https://hh.gbdev.io/game/a".into(),
        links: Vec::new(),
        rights: RightsEvidence {
            source_availability: known(SourceAvailability::Available {
                source_url: Some(repository.into()),
            }),
            ..Default::default()
        },
    }
}

fn facts(full_name: &str, own_terms: bool) -> GithubRepositoryFacts {
    GithubRepositoryFacts {
        repository_id: 1,
        full_name: full_name.into(),
        html_url: format!("https://github.com/{full_name}"),
        spdx_id: None,
        own_terms,
    }
}

#[test]
fn the_developers_own_published_release_needs_no_licence_but_must_be_theirs() {
    let mut a = artifact();
    a.rights = RightsEvidence::default();
    a.acquisition.mode = ArtifactAcquisitionMode::BrowserRequired;
    a.acquisition.link_url = Some("https://github.com/Dev/Game/releases/download/v1/a.gb".into());
    let listing = |prerelease| HomebrewArtifactListing {
        project: project("").id,
        release: Some(crate::homebrew_artifact::HomebrewRelease {
            prerelease,
            ..Default::default()
        }),
        artifacts: vec![a.clone()],
    };
    let recorded = project("https://github.com/dev/game");
    let credited = ["Dev".to_string()];
    let verify =
        |origin, answered| DeveloperRelease::verify(origin, &recorded, &credited, &answered);
    let theirs = verify(CatalogueOrigin::Hub, facts("Dev/Game", false)).unwrap();
    assert!(verify(CatalogueOrigin::BuiltIn, facts("dev/game", false)).is_some());
    assert!(verify(CatalogueOrigin::OpenedFile, facts("dev/game", false)).is_none());
    assert!(verify(CatalogueOrigin::Hub, facts("someone/game", false)).is_none());
    let by = |names: &[&str], spdx: Option<&str>| {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        let mut answered = facts("dev/game", false);
        answered.spdx_id = spdx.map(str::to_string);
        DeveloperRelease::verify(CatalogueOrigin::Hub, &recorded, &names, &answered)
    };
    assert!(
        by(&["Somebody"], None).is_none(),
        "a Hub entry alone proves nothing"
    );
    assert!(by(&["Somebody", "Ada (dev)"], None).is_some());
    let licensed = by(&["Somebody"], Some("MIT")).unwrap();
    assert!(licensed.basis.contains("under MIT") && !licensed.basis.contains("own"));
    let mut proprietary = recorded.clone();
    proprietary.rights.asset_licence = known("All rights reserved".into());
    let stated = DeveloperRelease::verify(
        CatalogueOrigin::Hub,
        &proprietary,
        &credited,
        &facts("dev/game", false),
    );
    assert!(
        stated.unwrap().restricted,
        "what the listing states counts too"
    );

    let check =
        |kind, prerelease, developer: Option<&DeveloperRelease>, artifact: &HomebrewArtifact| {
            let release = listing(prerelease);
            allowed(
                Offer::Github {
                    release: &release,
                    developer,
                },
                kind,
                artifact,
            )
        };
    use HomebrewKind::*;
    assert!(check(Free, false, Some(&theirs), &a));
    assert!(check(GameDemo, false, Some(&theirs), &a));
    assert!(
        !check(Free, false, None, &a),
        "a repository alone is not permission"
    );
    assert!(!check(Commercial, false, Some(&theirs), &a));
    assert!(!check(Unknown, false, Some(&theirs), &a));
    assert!(
        !check(Free, true, Some(&theirs), &a),
        "not a published release"
    );
    let restricted = verify(CatalogueOrigin::Hub, facts("dev/game", true)).unwrap();
    assert!(
        !check(Free, false, Some(&restricted), &a),
        "stated terms are respected"
    );
    let mut stated = a.clone();
    stated.rights.software_licence = known("No redistribution or emulation".into());
    assert!(!check(Free, false, Some(&theirs), &stated));
    let mut raw = a.clone();
    raw.acquisition.link_url = Some("https://github.com/dev/game/raw/main/a.gb".into());
    assert!(!check(Free, false, Some(&theirs), &raw));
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
    match decide(Offer::Hub, HomebrewKind::Free, artifact) {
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
            &serve(302, Some("https://elsewhere.example/a.gb".into())),
            dir.path()
        )
        .is_err(),
        "the Hub may not send the download to another site"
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
