use super::*;
use crate::homebrew_acquire::{CatalogueOrigin, Decision, DeveloperRelease, HomebrewKind, decide};
use crate::homebrew_hub::HubCatalogue;
use crate::mod_download_transport::{ModDownloadFailure, ModDownloadResponse};
use crate::synthetic_media;
use std::collections::HashMap;
use std::io::Cursor;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\npicture";

#[derive(Default)]
struct Site(HashMap<String, Vec<u8>>, HashMap<String, String>);
impl ModDownloadBackend for Site {
    fn get(&self, url: &str) -> Result<ModDownloadResponse, ModDownloadFailure> {
        if let Some(to) = self.1.get(url) {
            return Ok(ModDownloadResponse {
                status: 302,
                content_length: None,
                location: Some(to.clone()),
                body: Box::new(Cursor::new(Vec::new())),
            });
        }
        let body = self.0.get(url).cloned();
        Ok(ModDownloadResponse {
            status: if body.is_some() { 200 } else { 404 },
            content_length: body.as_ref().map(|b| b.len() as u64),
            location: None,
            body: Box::new(Cursor::new(body.unwrap_or_default())),
        })
    }
}

struct World {
    _dir: tempfile::TempDir,
    paths: HomebrewPaths,
    target: LibraryTarget,
    site: Site,
    project: HomebrewProjectId,
    approved: ApprovedDownload,
    details: ImportDetails,
}

/// A hub with one NES game, and an empty EmuWiz profile.
fn world(rom: Vec<u8>) -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (data, config) = (root.join("data"), root.join("config"));
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(root.join("mnt")).unwrap();
    let target = LibraryTarget {
        config: config.join("config.toml"),
        database: data.join("library.sqlite3"),
    };
    fs::write(
        &target.config,
        format!(
            "source_folders = []\nmount_root = {:?}\nratarmount_bin = \"ratarmount\"\n",
            root.join("mnt")
        ),
    )
    .unwrap();
    let hub = HubCatalogue::from_response(
        &serde_json::json!({"results": 1, "entries": [{
            "slug": "annalog", "title": "Concentration: Room / <b>", "developer": "Damian & Co",
            "platform": "NES", "typetag": "game", "gameLicense": "GPL-3.0-or-later",
            "basepath": "database-nes", "date": "2010-03-04", "description": "Find <pairs>.",
            "files": [{"filename": "croom.nes", "default": true}], "screenshots": ["t.png"]}]}),
        1,
    )
    .unwrap();
    let entry = hub.entries().next().unwrap().clone();
    let source = crate::homebrew_trusted::trusted_source(&entry.project.id).unwrap();
    let answered = crate::homebrew_github::GithubRepositoryFacts {
        repository_id: source.repository_id,
        full_name: source.repository.into(),
        html_url: format!("https://github.com/{}", source.repository),
        spdx_id: source.licence.map(str::to_string),
        own_terms: false,
        fork: false,
    };
    let developer = DeveloperRelease::verify(CatalogueOrigin::Hub, &entry.project.id, &answered);
    let mut release = entry.listing.clone();
    release.release = Some(Default::default());
    release.artifacts[0].acquisition.link_url = Some(format!(
        "https://github.com/{}/releases/download/v0.02a/croom.nes",
        source.repository
    ));
    let artifact = &release.artifacts[0];
    let Decision::Allowed(approved) =
        decide(developer.as_ref(), HomebrewKind::Free, &release, artifact)
    else {
        panic!("not allowed")
    };
    let mut site = Site::default();
    site.0.insert(approved.url().into(), rom);
    site.0
        .insert(entry.details.picture_urls[0].clone(), PNG.to_vec());
    World {
        paths: HomebrewPaths::under(&data),
        target,
        site,
        project: entry.project.id.clone(),
        approved: *approved,
        details: ImportDetails {
            title: entry.project.title.clone(),
            developer: entry.details.developers.first().cloned(),
            description: entry.details.description.clone(),
            released: entry.details.released.clone(),
            picture_urls: entry.details.picture_urls.clone(),
        },
        _dir: dir,
    }
}

impl World {
    fn import(&self) -> Result<Imported, String> {
        import(
            &self.paths,
            &self.target,
            &self.project,
            &self.approved,
            &self.details,
            &self.site,
            7,
        )
    }
    fn library(&self) -> Vec<(PathBuf, Option<String>, bool)> {
        crate::Database::open_read_only(&self.target.database)
            .unwrap()
            .load_archives()
            .unwrap()
            .into_iter()
            .map(|a| {
                (
                    a.absolute_path,
                    a.platform,
                    a.last_verified_missing_at.is_none(),
                )
            })
            .collect()
    }
}

#[test]
fn a_game_is_downloaded_checked_added_to_the_library_and_taken_out_again() {
    let w = world(synthetic_media::nes_ines());
    let done = w.import().unwrap();
    assert_eq!(done.note, None);
    let path = done.receipt.path.clone();
    assert_eq!(path.file_name().unwrap(), "Concentration Room b.nes");
    assert_eq!(fs::read(&path).unwrap(), synthetic_media::nes_ines());
    let rows = w.library();
    assert_eq!(rows.len(), 1);
    assert_eq!((&rows[0].0, rows[0].1.as_deref()), (&path, Some("NES")));
    assert_eq!(installed(&w.paths).unwrap(), vec![done.receipt.clone()]);
    assert_eq!(done.receipt.licence, "GPL-3.0");

    // The artwork index finds the description and picture by exact path.
    let provider =
        crate::emulator_environment::es_de_metadata::discover_provider_snapshot_with_rom_root(
            &done.media,
            1,
            Some(&done.games),
        );
    let found = provider.lookup_path("NES", &path).expect("gamelist entry");
    assert_eq!(found.entry.description.as_deref(), Some("Find <pairs>."));
    assert_eq!(found.entry.developer.as_deref(), Some("Damian & Co"));
    assert!(found.media.cover.unwrap().readable);
    assert!(found.media.screenshot.unwrap().readable);

    // Doing it again changes nothing.
    assert_eq!(w.import().unwrap().receipt.path, path);
    assert_eq!(w.library().len(), 1);
    assert_eq!(installed(&w.paths).unwrap().len(), 1);

    // Another catalogue's listing of the same file adds no second entry.
    let mut again = w.details.clone();
    again.developer = None;
    let other = HomebrewProjectId {
        provider_id: "other".into(),
        ..w.project.clone()
    };
    let second = import(&w.paths, &w.target, &other, &w.approved, &again, &w.site, 8).unwrap();
    assert_eq!(second.receipt.path, path);
    assert_eq!(installed(&w.paths).unwrap().len(), 2);
    let list = fs::read_to_string(done.media.join("gamelists/nes/gamelist.xml")).unwrap();
    assert_eq!(list.matches("<game>").count(), 1);

    let removed = remove(&w.paths, &w.target, &path).unwrap();
    assert!(!path.exists());
    assert_eq!(
        fs::read(removed.removed_to.unwrap()).unwrap(),
        synthetic_media::nes_ines(),
        "the file is kept"
    );
    assert!(installed(&w.paths).unwrap().is_empty());
    assert!(
        w.library().iter().all(|row| !row.2),
        "no longer listed as present"
    );
    assert!(remove(&w.paths, &w.target, &path).is_err());
    // And back.
    assert_eq!(w.import().unwrap().receipt.path, path);
    assert_eq!(installed(&w.paths).unwrap().len(), 1);
    let record = fs::read_to_string(w.paths.receipts()).unwrap();
    assert!(
        record.contains("/removed/"),
        "where the first copy went is kept"
    );
}

#[test]
fn a_folder_taken_out_of_sources_stays_out() {
    let w = world(synthetic_media::nes_ines());
    let path = w.import().unwrap().receipt.path;
    let text = fs::read_to_string(&w.target.config).unwrap();
    fs::remove_file(&w.target.config).unwrap();
    remove(&w.paths, &w.target, &path).unwrap();
    assert!(!w.target.config.exists());
    fs::write(
        &w.target.config,
        text.replace("enabled = true", "enabled = false"),
    )
    .unwrap();
    let _ = w.import();
    let kept = installed(&w.paths).unwrap();
    assert!(text.contains("enabled = true") && kept.len() == 1);
    assert!(
        remove(&w.paths, &w.target, &path)
            .unwrap_err()
            .contains("turned off")
    );
    assert!(path.is_file(), "nothing moved");
}

/// Every file below a folder, and whether any holds the text.
fn holds(dir: &Path, needle: &str) -> bool {
    fs::read_dir(dir).unwrap().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            holds(&path, needle)
        } else {
            let bytes = fs::read(&path).unwrap();
            bytes
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
        }
    })
}

#[test]
fn a_temporary_signed_address_is_never_kept_or_shown() {
    let mut w = world(synthetic_media::nes_ines());
    let root = fs::canonicalize(w._dir.path()).unwrap();
    let source = w.approved.url().to_string();
    let rom = w.site.0.remove(&source).unwrap();
    let signed = "https://files.example.test/a.nes?sig=NOT-A-REAL-SIGNATURE&jwt=NOT-A-REAL-ONE#x";
    w.site.1.insert(source.clone(), signed.into());

    // A failure says nothing of it either.
    let error = w.import().unwrap_err();
    assert!(
        !error.contains("NOT-A-REAL") && !error.contains("sig="),
        "{error}"
    );

    w.site.0.insert(signed.into(), rom);
    let done = w.import().unwrap();
    assert_eq!(done.receipt.source_url, source);
    assert_eq!(done.receipt.served_by, "files.example.test");
    assert!(!format!("{done:?}").contains("NOT-A-REAL"));
    assert!(
        holds(&root, "files.example.test"),
        "the search reads the receipt"
    );
    for (case, marker) in ["NOT-A-REAL", "sig=", "jwt="].into_iter().enumerate() {
        assert!(
            !holds(&root, marker),
            "a signed-address marker was stored (case {case})"
        );
    }
}

#[test]
fn a_file_that_is_not_the_listed_game_is_refused_and_nothing_is_added() {
    for rom in [
        b"<html>not found</html>".repeat(2000),
        synthetic_media::gba(),
    ] {
        let w = world(rom);
        assert!(w.import().unwrap_err().contains("not kept"));
        assert!(!w.paths.games().exists());
        assert!(!w.target.database.exists());
        assert!(installed(&w.paths).unwrap().is_empty());
    }
}

#[test]
fn an_existing_file_is_never_replaced() {
    let w = world(synthetic_media::nes_ines());
    let folder = w.paths.games().join("nes");
    fs::create_dir_all(&folder).unwrap();
    let taken = folder.join("Concentration Room b.nes");
    fs::write(&taken, b"mine").unwrap();
    let path = w.import().unwrap().receipt.path;
    assert_ne!(path, taken);
    assert_eq!(fs::read(&taken).unwrap(), b"mine");
    assert!(
        remove(&w.paths, &w.target, &taken).is_err(),
        "not EmuWiz's file"
    );
    assert_eq!(fs::read(&taken).unwrap(), b"mine");
}

#[test]
fn a_changed_game_is_left_alone() {
    let w = world(synthetic_media::nes_ines());
    let path = w.import().unwrap().receipt.path;
    fs::write(&path, b"patched").unwrap();
    assert!(remove(&w.paths, &w.target, &path).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"patched");
}

#[test]
fn a_game_folder_swapped_for_a_link_is_left_alone() {
    let w = world(synthetic_media::nes_ines());
    let path = w.import().unwrap().receipt.path;
    let folder = path.parent().unwrap().to_path_buf();
    let elsewhere = w._dir.path().join("elsewhere");
    fs::rename(&folder, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
    assert!(remove(&w.paths, &w.target, &path).is_err());
    let outside = elsewhere.join(path.file_name().unwrap());
    assert_eq!(fs::read(outside).unwrap(), synthetic_media::nes_ines());
}

#[test]
fn a_missing_picture_does_not_stop_the_game() {
    let mut w = world(synthetic_media::nes_ines());
    w.site.0.retain(|url, _| !url.ends_with(".png"));
    assert!(w.import().unwrap().receipt.path.is_file());
}

#[test]
fn a_failed_download_changes_nothing() {
    let mut w = world(synthetic_media::nes_ines());
    w.site.0.clear();
    assert!(w.import().is_err());
    assert!(!w.target.database.exists() && !w.paths.games().exists());
}

#[test]
fn headers_decide_the_system_and_colour() {
    assert_eq!(
        inspect_rom(&synthetic_media::nes_ines()).unwrap().system,
        "nes"
    );
    assert_eq!(
        inspect_rom(&synthetic_media::gameboy(0x00))
            .unwrap()
            .extension,
        "gb"
    );
    assert_eq!(
        inspect_rom(&synthetic_media::gameboy(0x80))
            .unwrap()
            .extension,
        "gbc"
    );
    assert_eq!(
        inspect_rom(&synthetic_media::gameboy(0xC0))
            .unwrap()
            .extension,
        "gbc"
    );
    assert!(inspect_rom(b"NES\x1a").is_none());
    assert!(inspect_rom(&[0; 0x8000]).is_none());
}

#[test]
fn titles_become_plain_file_names() {
    for (title, stem) in [
        ("../../etc/passwd", "etc passwd"),
        (".hidden", "hidden"),
        ("-rf", "rf"),
        ("A\0B\n/C", "A B C"),
        ("///", "Homebrew"),
        ("Pokémon-like!", "Pokémon-like!"),
    ] {
        assert_eq!(file_stem(title), stem);
    }
    assert!(file_stem(&"é".repeat(400)).len() <= 82);
}

fn act_at(step: Before, run: impl FnOnce() + 'static) {
    AT_STEP.with(|h| *h.borrow_mut() = Some((step, Box::new(run))));
}

fn kept_files(w: &World) -> Vec<(String, Vec<u8>)> {
    let mut found: Vec<_> = fs::read_dir(w.paths.removed())
        .map(|dir| {
            dir.flatten()
                .map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    (name, fs::read(e.path()).unwrap())
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

#[test]
fn a_file_put_in_the_games_place_while_it_moves_is_never_deleted() {
    for step in [Before::Link, Before::Move] {
        let w = world(synthetic_media::nes_ines());
        let path = w.import().unwrap().receipt.path;
        let elsewhere = w._dir.path().join("elsewhere.nes");
        let (from, to) = (path.clone(), elsewhere.clone());
        act_at(step, move || {
            fs::rename(&from, &to).unwrap();
            fs::write(&from, b"someone else's file").unwrap();
        });
        let error = remove(&w.paths, &w.target, &path).unwrap_err();
        assert_eq!(fs::read(&path).unwrap(), b"someone else's file", "{step:?}");
        assert_eq!(fs::read(&elsewhere).unwrap(), synthetic_media::nes_ines());
        let kept = kept_files(&w);
        match step {
            Before::Link => {
                assert!(kept.is_empty(), "{kept:?}");
                assert!(error.contains("changed"), "{error}");
            }
            _ => {
                assert_eq!(kept.len(), 1, "{kept:?}");
                assert_eq!(kept[0].1, synthetic_media::nes_ines());
                assert!(error.contains("Another file appeared"), "{error}");
            }
        }
        let receipts = load_receipts(&w.paths.prepared().unwrap()).unwrap();
        assert!(receipts.receipts.iter().all(|r| !r.removing), "{step:?}");
    }
}

#[test]
fn a_removal_stopped_part_way_is_settled_when_the_list_is_read() {
    for step in [Before::Link, Before::Move, Before::Finish] {
        let w = world(synthetic_media::nes_ines());
        let path = w.import().unwrap().receipt.path;
        act_at(step, || panic!("stopped"));
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            remove(&w.paths, &w.target, &path)
        }));
        assert!(stopped.is_err(), "{step:?}");
        let listed = installed(&w.paths).unwrap();
        let kept = kept_files(&w);
        if step == Before::Finish {
            assert!(listed.is_empty(), "{step:?}");
            assert!(!path.exists());
            assert_eq!(kept.len(), 1, "{kept:?}");
            assert_eq!(kept[0].1, synthetic_media::nes_ines());
            assert!(!kept[0].0.ends_with(".leaving"));
        } else {
            assert_eq!(listed.len(), 1, "{step:?}");
            assert!(kept.is_empty(), "{step:?}: {kept:?}");
            // The controls work again.
            remove(&w.paths, &w.target, &path).unwrap();
            assert_eq!(kept_files(&w).len(), 1);
        }
        let receipts = load_receipts(&w.paths.prepared().unwrap()).unwrap();
        assert!(receipts.receipts.iter().all(|r| !r.removing), "{step:?}");
    }
}

#[test]
fn a_file_that_appears_at_the_passing_name_is_never_replaced() {
    let w = world(synthetic_media::nes_ines());
    let path = w.import().unwrap().receipt.path;
    let removed = w.paths.prepared().unwrap().removed();
    act_at(Before::Move, move || {
        for entry in fs::read_dir(&removed).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            fs::write(
                removed.join(format!(".{name}.leaving")),
                b"someone else's file",
            )
            .unwrap();
        }
    });
    let error = remove(&w.paths, &w.target, &path).unwrap_err();
    assert!(error.contains("Could not move"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), synthetic_media::nes_ines());
    let kept = kept_files(&w);
    assert_eq!(kept.len(), 1, "only the other file stays: {kept:?}");
    assert!(kept[0].0.ends_with(".leaving"));
    assert_eq!(kept[0].1, b"someone else's file");
    assert_eq!(
        installed(&w.paths).unwrap().len(),
        1,
        "the game is still listed"
    );
}

#[test]
fn an_identical_file_someone_else_put_there_is_not_taken_over() {
    let w = world(synthetic_media::nes_ines());
    let folder = w.paths.games().join("nes");
    fs::create_dir_all(&folder).unwrap();
    let theirs = folder.join("Concentration Room b.nes");
    fs::write(&theirs, synthetic_media::nes_ines()).unwrap();
    let path = w.import().unwrap().receipt.path;
    assert_ne!(path, theirs, "a name of its own");
    assert!(
        remove(&w.paths, &w.target, &theirs).is_err(),
        "not EmuWiz's file"
    );
    assert_eq!(fs::read(&theirs).unwrap(), synthetic_media::nes_ines());
    // A second download of the same game reuses only EmuWiz's own copy.
    assert_eq!(w.import().unwrap().receipt.path, path);
    remove(&w.paths, &w.target, &path).unwrap();
    assert!(theirs.is_file(), "still where its owner put it");
}
