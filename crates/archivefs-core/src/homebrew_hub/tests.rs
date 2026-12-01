use super::*;
use serde_json::json;
use std::cell::RefCell;

pub(crate) fn response() -> Value {
    json!({"results": 7, "page_total": 1, "entries": [
        {"slug": "croom", "title": "Concentration Room", "developer": "Damian Yerrick",
         "platform": "NES", "typetag": "game", "gameLicense": "GPL-3.0-or-later",
         "basepath": "database-nes", "date": "2010-03-04", "description": "Find pairs.",
         "website": "https://example.org/croom", "repository": "https://github.com/pinobatch/croom-nes",
         "files": [{"filename": "croom.pdf"}, {"filename": "croom.nes", "default": true, "playable": true}],
         "screenshots": ["anim.gif", "croom-title.png", "../../escape.png"]},
        {"slug": "unlicensed", "title": "No Licence", "developer": [{"name": "A", "link": "https://a.example/"}, "B"],
         "platform": "GBC", "typetag": "game", "basepath": "database-gb",
         "files": [{"filename": "files/x.cgb", "default": true}], "screenshots": []},
        {"slug": "sold", "title": "Sold", "commercial": true, "platform": "GBA", "typetag": "game",
         "license": "MIT", "basepath": "database-gba", "website": [{"url": "https://shop.example/"}],
         "files": [{"filename": "sold.gba", "default": true}], "screenshots": []},
        {"slug": "sample", "title": "Sample", "commercial": true, "platform": "GBA", "typetag": "game",
         "license": "MIT", "basepath": "database-gba",
         "files": [{"filename": "s_v1_demo.gba", "default": true, "description": "Demo"}], "screenshots": []},
        {"slug": "hack", "title": "Hack", "typetag": "hackrom", "license": "MIT", "basepath": "database-gb",
         "platform": "GB", "files": [{"filename": "h.gb"}], "screenshots": []},
        {"slug": "away", "title": "Elsewhere", "platform": "GB", "typetag": "game", "license": "MIT",
         "basepath": "../other", "files": [{"filename": "a.gb"}], "screenshots": ["a.png"]},
        {"title": "no slug", "basepath": "database-gb"}
    ]})
}

#[test]
fn an_answer_with_no_entries_is_refused() {
    for empty in [
        json!({"results": 0, "entries": []}),
        json!({"entries": [1]}),
    ] {
        assert!(HubCatalogue::from_response(&empty, 1).is_err());
    }
}

fn find<'a>(catalogue: &'a HubCatalogue, slug: &str) -> &'a HubEntry {
    catalogue
        .entries()
        .find(|e| e.project.id.provider_id == slug)
        .unwrap()
}

#[test]
fn entries_carry_developer_description_pictures_and_release() {
    let catalogue = HubCatalogue::from_response(&response(), 5).unwrap();
    assert_eq!(catalogue.entries().count(), 6);
    assert_eq!(
        catalogue.not_shown, 1,
        "an unusable entry is counted, not hidden"
    );
    let croom = find(&catalogue, "croom");
    assert_eq!(croom.details.kind, HomebrewKind::Free);
    assert_eq!(croom.details.developers, ["Damian Yerrick"]);
    assert_eq!(croom.details.description.as_deref(), Some("Find pairs."));
    assert_eq!(croom.details.released.as_deref(), Some("2010-03-04"));
    assert_eq!(
        croom.details.official_page.as_deref(),
        Some("https://example.org/croom")
    );
    assert_eq!(
        croom.details.picture_urls,
        ["https://hh3.gbdev.io/static/database-nes/entries/croom/croom-title.png"],
        "no animated picture EmuWiz cannot show, and nothing outside the entry"
    );
    assert_eq!(
        croom.listing.artifacts.len(),
        1,
        "only games are files to import"
    );
    let file = &croom.listing.artifacts[0];
    assert_eq!(
        file.acquisition.link_url.as_deref(),
        Some("https://hh3.gbdev.io/static/database-nes/entries/croom/croom.nes")
    );
    assert_eq!(
        file.acquisition.mode,
        ArtifactAcquisitionMode::BrowserRequired
    );
    assert_eq!(croom.platform(), Some("NES"));
}

#[test]
fn kinds_follow_the_entry_and_no_hub_copy_is_for_direct_download() {
    let catalogue = HubCatalogue::from_response(&response(), 5).unwrap();
    let mode = |slug: &str| find(&catalogue, slug).listing.artifacts[0].acquisition.mode;
    assert_eq!(
        find(&catalogue, "sold").details.kind,
        HomebrewKind::Commercial
    );
    assert_eq!(mode("sold"), ArtifactAcquisitionMode::BrowserRequired);
    assert_eq!(
        find(&catalogue, "sold").details.official_page.as_deref(),
        Some("https://shop.example/")
    );
    assert_eq!(
        find(&catalogue, "sample").details.kind,
        HomebrewKind::Commercial
    );
    assert_eq!(mode("sample"), ArtifactAcquisitionMode::BrowserRequired);
    assert_eq!(
        find(&catalogue, "hack").details.kind,
        HomebrewKind::Modification
    );
    assert_eq!(mode("hack"), ArtifactAcquisitionMode::BrowserRequired);
    assert_eq!(mode("unlicensed"), ArtifactAcquisitionMode::BrowserRequired);
    assert_eq!(
        find(&catalogue, "unlicensed").details.developers,
        ["A", "B"]
    );
    let away = find(&catalogue, "away");
    assert!(away.listing.artifacts.is_empty() && away.details.picture_urls.is_empty());
}

#[test]
fn file_addresses_cannot_leave_their_entry() {
    for bad in [
        "../x.gb",
        "a/../x.gb",
        "/x.gb",
        "a\\x.gb",
        "a//x.gb",
        ".",
        "",
    ] {
        assert_eq!(file_url("database-gb", "s", bad), None, "{bad:?}");
    }
    assert_eq!(
        file_url("database-gb", "s", "files/a b?#.gb").as_deref(),
        Some("https://hh3.gbdev.io/static/database-gb/entries/s/files/a%20b%3F%23.gb")
    );
}

struct Fake(RefCell<Result<Vec<u8>, HubError>>);
impl HubTransport for Fake {
    fn catalogue(&self, url: &str) -> Result<Vec<u8>, HubError> {
        assert!(url.starts_with("https://hh3.gbdev.io/api/search?"));
        self.0.replace(Err(HubError::Transport("offline".into())))
    }
}

#[test]
fn a_failed_refresh_keeps_the_saved_catalogue() {
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("a/hub.json");
    assert!(HubCatalogue::load_saved(&saved).unwrap().is_none());
    let fake = Fake(RefCell::new(Ok(serde_json::to_vec(&response()).unwrap())));
    HubCatalogue::refresh(&fake, &saved, 42).unwrap();
    assert!(HubCatalogue::refresh(&fake, &saved, 43).is_err());
    let bad = Fake(RefCell::new(Ok(b"{\"entries\": [1]}".to_vec())));
    assert!(HubCatalogue::refresh(&bad, &saved, 44).is_err());
    let again = HubCatalogue::load_saved(&saved).unwrap().unwrap();
    assert_eq!((again.fetched_at_unix, again.entries().count()), (42, 6));
}

#[test]
fn provider_traits_reject_another_providers_project() {
    let catalogue = HubCatalogue::from_response(&response(), 5).unwrap();
    assert_eq!(catalogue.discover_projects(" concentr ").unwrap().len(), 1);
    let mut id = find(&catalogue, "croom").project.id.clone();
    assert_eq!(catalogue.artifact_releases(&id).unwrap().len(), 1);
    id.provider = HomebrewProviderId::new("github").unwrap();
    assert!(catalogue.artifact_releases(&id).is_err());
}
