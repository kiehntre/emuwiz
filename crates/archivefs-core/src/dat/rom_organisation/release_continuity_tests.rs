//! Release-candidate continuity run (owner 2026-12-03): a single rename and a
//! bulk Organise move go Preview -> Apply -> Undo through the same core
//! functions the GUI calls, and RetroArch playlists, ES-DE gamelists and
//! ES-DE artwork follow each change and come back with the Undo.
//!
//! Scratch only: every file lives in a temporary folder that stands in for
//! HOME, inside the test binary's own isolated profile. Ignored by default;
//! run the built test binary explicitly where no RetroArch or ES-DE process
//! is visible (a separate PID namespace), e.g.
//!
//! ```text
//! bwrap --dev-bind / / --unshare-pid --proc /proc --tmpfs /dev/input \
//!   <test binary> --ignored --exact \
//!   dat::rom_organisation::release_continuity_tests::release_continuity_single_rename_and_bulk_move_follow_and_undo
//! ```
//!
//! It exercises the release-candidate source, not GUI clicks.

use super::game_rename::{RetroArchSaveLocations, apply_game_rename, preview_game_rename};
use super::playlist_follow::{FollowKind, applied_moves, follow_in_home, undone_moves};
use super::rollback_organisation_transaction;
use crate::folder_platform_check::organise::{apply, plan_organisation, prepare};
use crate::folder_platform_check::{Finding, Tier};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Fail closed unless the test binary's own isolation is active (HOME in a
/// private `emuwiz-test-env` tree, EmuWiz and XDG overrides removed: see
/// `test_environment`) and nothing that would make the follow-up step stand
/// aside is visible.
fn require_scratch_profile() {
    assert!(
        std::env::var_os(crate::test_environment::REAL_ENVIRONMENT_OPT_IN).is_none(),
        "never run this with the real environment"
    );
    let home = std::fs::canonicalize(std::env::var_os("HOME").expect("HOME is set")).unwrap();
    assert!(
        home.to_string_lossy().contains("emuwiz-test-env"),
        "HOME must be the test binary's private tree, not {}",
        home.display()
    );
    for name in ["EMUWIZ_DATA_HOME", "EMUWIZ_CONFIG_HOME"] {
        assert!(std::env::var_os(name).is_none(), "{name} must be cleared");
    }
    assert!(
        !crate::retroarch_playlist_relink::retroarch_is_running(),
        "RetroArch is visible: run in a separate PID namespace (bwrap --unshare-pid --proc /proc)"
    );
    assert!(
        !crate::es_de_gamelist_relink::es_de_may_be_running(),
        "ES-DE is visible: run in a separate PID namespace"
    );
}

struct Home {
    _temp: tempfile::TempDir,
    home: PathBuf,
    roms: PathBuf,
    db: crate::Database,
    journal: PathBuf,
}

fn put(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn gamelist(games: &[&str]) -> String {
    let mut xml = String::from("<?xml version=\"1.0\"?>\n<gameList>\n");
    for game in games {
        let stem = game.rsplit_once('.').map_or(*game, |(s, _)| s);
        xml.push_str(&format!(
            "\t<game>\n\t\t<path>./{game}</path>\n\t\t<name>{stem}</name>\n\t\t<rating>0.8</rating>\n\t</game>\n"
        ));
    }
    xml.push_str("</gameList>\n");
    xml
}

fn playlist(paths: &[&Path]) -> String {
    let items: Vec<serde_json::Value> = paths
        .iter()
        .map(|p| serde_json::json!({"path": p.to_string_lossy(), "label": "Game"}))
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({"version": "1.5", "items": items})).unwrap()
}

fn listed(file: &Path) -> Vec<String> {
    let value: serde_json::Value = serde_json::from_str(&read(file)).unwrap();
    value["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["path"].as_str().unwrap().to_string())
        .collect()
}

/// A scratch HOME: `ROMs/snes` holds a game to rename and two NES games
/// filed under SNES; `ROMs/nes` exists already, so Organise moves them there.
fn home() -> Home {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let roms = home.join("ROMs");
    for (file, bytes) in [
        ("snes/Rename Me (USA).sfc", &b"SNES synthetic rename"[..]),
        ("snes/Bulk One (USA).nes", b"NES\x1a synthetic bulk one"),
        ("snes/Bulk Two (USA).nes", b"NES\x1a synthetic bulk two"),
        ("nes/Anchor (USA).nes", b"NES\x1a synthetic anchor"),
    ] {
        put(&roms.join(file), bytes);
    }
    let mut db = crate::Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    db.register_source_folders(std::slice::from_ref(&roms))
        .unwrap();
    let folder = db.list_source_folders().unwrap()[0].id;
    // Only these two have a manual system; the misfiled NES games have none,
    // so Organise may correct them (a manual choice is never overridden).
    for file in ["snes/Bulk One (USA).nes", "snes/Bulk Two (USA).nes"] {
        let archive = crate::Archive::from_path_in_root(roms.join(file), &roms).unwrap();
        db.upsert_archive(folder, &roms, &archive).unwrap();
    }
    for (file, platform) in [
        ("snes/Rename Me (USA).sfc", "snes"),
        ("nes/Anchor (USA).nes", "nes"),
    ] {
        let archive = crate::Archive::from_path_in_root(roms.join(file), &roms).unwrap();
        let id = db
            .upsert_archive(folder, &roms, &archive)
            .unwrap()
            .archive_id;
        db.set_manual_platform(id, platform).unwrap();
    }
    // RetroArch playlists.
    let playlists = home.join(".config/retroarch/playlists");
    put(
        &playlists.join("Nintendo - Super Nintendo Entertainment System.lpl"),
        playlist(&[
            &roms.join("snes/Rename Me (USA).sfc"),
            &roms.join("snes/Bulk One (USA).nes"),
            &roms.join("snes/Bulk Two (USA).nes"),
        ])
        .as_bytes(),
    );
    // ES-DE gamelists and artwork.
    let es_de = home.join("ES-DE");
    put(
        &es_de.join("gamelists/snes/gamelist.xml"),
        gamelist(&[
            "Rename Me (USA).sfc",
            "Bulk One (USA).nes",
            "Bulk Two (USA).nes",
        ])
        .as_bytes(),
    );
    put(
        &es_de.join("gamelists/nes/gamelist.xml"),
        gamelist(&["Anchor (USA).nes"]).as_bytes(),
    );
    for stem in ["Rename Me (USA)", "Bulk One (USA)", "Bulk Two (USA)"] {
        put(
            &es_de.join(format!("downloaded_media/snes/covers/{stem}.png")),
            format!("cover of {stem}").as_bytes(),
        );
        put(
            &es_de.join(format!("downloaded_media/snes/screenshots/{stem}.png")),
            format!("screenshot of {stem}").as_bytes(),
        );
    }
    let journal = temp.path().join("journal");
    Home {
        _temp: temp,
        home,
        roms,
        db,
        journal,
    }
}

/// Every file the run may touch, with its contents, for the final comparison.
fn snapshot(h: &Home) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut stack = vec![h.home.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                stack.push(path);
            } else if !path.to_string_lossy().contains(".emuwiz-before-") {
                files.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

#[test]
#[ignore = "release-candidate continuity run: scratch profile, separate PID namespace"]
fn release_continuity_single_rename_and_bulk_move_follow_and_undo() {
    require_scratch_profile();
    let h = home();
    let before = snapshot(&h);
    let snes_list = h
        .home
        .join(".config/retroarch/playlists/Nintendo - Super Nintendo Entertainment System.lpl");
    let snes_gamelist = h.home.join("ES-DE/gamelists/snes/gamelist.xml");
    let nes_gamelist = h.home.join("ES-DE/gamelists/nes/gamelist.xml");
    let media = h.home.join("ES-DE/downloaded_media");
    let saves = RetroArchSaveLocations::default();
    let cancel = AtomicBool::new(false);

    // 1. Single rename: Preview -> Apply -> follow.
    let game = h.roms.join("snes/Rename Me (USA).sfc");
    let preview = preview_game_rename(&h.db, &game, "Renamed (USA)", 1, &saves).unwrap();
    let renamed = h.roms.join("snes/Renamed (USA).sfc");
    assert_eq!(preview.destination, renamed);
    assert!(game.exists(), "the preview changes nothing");
    let rename = apply_game_rename(&preview, &h.db, &h.journal, &cancel, &saves).unwrap();
    let rename_id = rename.transaction.transaction_id.clone();
    let line = follow_in_home(
        Some(&h.home),
        &h.journal,
        &[&rename_id],
        FollowKind::Follow,
        &applied_moves(&rename.transaction),
    )
    .expect("a follow-up line");
    println!("rename: {line}");
    assert!(renamed.exists() && !game.exists());
    assert!(listed(&snes_list).contains(&renamed.to_string_lossy().to_string()));
    assert!(read(&snes_gamelist).contains("<path>./Renamed (USA).sfc</path>"));
    assert!(!read(&snes_gamelist).contains("./Rename Me (USA).sfc"));
    assert_eq!(
        std::fs::read(media.join("snes/covers/Renamed (USA).png")).unwrap(),
        b"cover of Rename Me (USA)"
    );
    assert!(media.join("snes/screenshots/Renamed (USA).png").exists());

    // 2. Bulk Organise move: Preview -> Apply -> follow (cross-system).
    let s = |f: &str| h.roms.join(f);
    let finding = |path: PathBuf| Finding {
        archive_id: h
            .db
            .find_archive_id_by_absolute_path(&path)
            .unwrap()
            .unwrap(),
        title: "Game".into(),
        folder: path.parent().unwrap().to_path_buf(),
        path,
        assigned: "SNES".into(),
        assigned_source: Some("folder_alias".into()),
        tier: Tier::Confirmed,
        detected: "NES".into(),
        lines: vec!["release continuity run".into()],
        has_unh: false,
    };
    let findings = [
        finding(s("snes/Bulk One (USA).nes")),
        finding(s("snes/Bulk Two (USA).nes")),
    ];
    let refs: Vec<&Finding> = findings.iter().collect();
    let mut plans = plan_organisation(&refs, &[], std::slice::from_ref(&h.roms), 2);
    assert_eq!(plans.len(), 1);
    assert!(
        s("snes/Bulk One (USA).nes").exists(),
        "planning moves nothing"
    );
    prepare(&mut plans[0], &h.db).unwrap();
    let approved: BTreeSet<String> = plans[0]
        .plan
        .suggested()
        .map(|e| e.source_path.to_string_lossy().into_owned())
        .collect();
    assert_eq!(approved.len(), 2, "both NES games are proposed");
    let bulk = apply(&plans[0], &approved, &h.db, &h.journal, &cancel).unwrap();
    let bulk_id = bulk.transaction.transaction_id.clone();
    let moved = applied_moves(&bulk.transaction);
    assert_eq!(moved.len(), 2, "{moved:?}");
    for new in moved.values() {
        assert_eq!(
            new.parent(),
            Some(h.roms.join("nes").as_path()),
            "Organise uses the existing nes folder"
        );
    }
    let line = follow_in_home(
        Some(&h.home),
        &h.journal,
        &[&bulk_id],
        FollowKind::Follow,
        &moved,
    )
    .expect("a follow-up line");
    println!("bulk: {line}");
    let snes_items = listed(&snes_list);
    let nes_gl = read(&nes_gamelist);
    let snes_gl = read(&snes_gamelist);
    for stem in ["Bulk One (USA)", "Bulk Two (USA)"] {
        let new = h.roms.join(format!("nes/{stem}.nes"));
        assert!(new.exists());
        assert!(snes_items.contains(&new.to_string_lossy().to_string()));
        assert!(
            nes_gl.contains(&format!("<path>./{stem}.nes</path>")),
            "{nes_gl}"
        );
        assert!(!snes_gl.contains(&format!("./{stem}.nes")), "{snes_gl}");
        assert_eq!(
            std::fs::read(media.join(format!("nes/covers/{stem}.png"))).unwrap(),
            format!("cover of {stem}").as_bytes()
        );
        assert!(media.join(format!("nes/screenshots/{stem}.png")).exists());
        assert!(!media.join(format!("snes/covers/{stem}.png")).exists());
    }

    // 3. Undo, newest first (as Organise's Undo and History do).
    for (transaction, id) in [(bulk.transaction, bulk_id), (rename.transaction, rename_id)] {
        let root = PathBuf::from(&transaction.source_scan_root);
        let earlier = transaction.clone();
        let mut transaction = transaction;
        rollback_organisation_transaction(&mut transaction, &h.journal, &cancel, &root).unwrap();
        let back = undone_moves(&earlier, &transaction);
        assert!(!back.is_empty());
        let line = follow_in_home(Some(&h.home), &h.journal, &[&id], FollowKind::Undo, &back)
            .expect("a follow-up line");
        println!("undo: {line}");
    }

    // Everything is back: games, playlist, both gamelists and all artwork.
    let after = snapshot(&h);
    let names = |files: &[(PathBuf, Vec<u8>)]| {
        files
            .iter()
            .map(|(p, _)| p.strip_prefix(&h.home).unwrap().to_path_buf())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&after), names(&before), "the same files, same places");
    for ((path, old), (_, new)) in before.iter().zip(&after) {
        if path.extension().is_some_and(|e| e == "lpl") {
            assert_eq!(listed(path), {
                let value: serde_json::Value = serde_json::from_slice(old).unwrap();
                value["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["path"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            });
        } else {
            assert_eq!(
                String::from_utf8_lossy(new),
                String::from_utf8_lossy(old),
                "{} is restored",
                path.display()
            );
        }
    }
    println!("release continuity run: rename + bulk move followed and undone; all restored");
}
