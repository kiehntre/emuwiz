//! Synthetic saves in temporary folders only.

use super::*;
use archivefs_core::save_library::EmulatorProfile;
use std::fs;
use std::time::{Duration, Instant};

/// A DuckStation state with a 2×2 screenshot.
fn state_file(title: &str, serial: &str, game: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(0x4343_5544u32.to_le_bytes());
    bytes.extend(94u32.to_le_bytes());
    for (text, size) in [(title, 128), (serial, 32)] {
        let mut field = text.as_bytes().to_vec();
        field.resize(size, 0);
        bytes.extend(&field);
    }
    let length = game.len() as u32;
    for word in [length, 224, 0, 0, 2, 2, 16, 224 + length, 0, 0, 0, 0, 0, 0] {
        bytes.extend(u32::to_le_bytes(word));
    }
    bytes.extend(game.as_bytes());
    bytes.extend([120; 16]);
    bytes
}

struct Scene {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ctx: egui::Context,
    state: State,
}

fn scene() -> Scene {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let duck = root.join("duck");
    fs::create_dir_all(duck.join("savestates")).unwrap();
    fs::create_dir_all(duck.join("memcards")).unwrap();
    fs::write(
        duck.join("savestates/SLES-03784_2.sav"),
        state_file("Star Racer", "SLES-03784", "/games/Star.chd"),
    )
    .unwrap();
    fs::write(
        duck.join("memcards/game.mcd"),
        super::super::memory_cards::tests::ps1_card(b"BASLUS-00067SAVE"),
    )
    .unwrap();
    let state = State::for_test(
        SearchRoots {
            profiles: vec![EmulatorProfile {
                emulator: StateEmulator::DuckStation,
                root: duck,
            }],
            ..SearchRoots::default()
        },
        Folders {
            card_backups: root.join("data/card-backups"),
            backups: root.join("data/backups"),
            exports: root.join("data/exports"),
            links: root.join("data/links.json"),
        },
    );
    Scene {
        _dir: dir,
        root,
        ctx: egui::Context::default(),
        state,
    }
}

fn wait(state: &mut State, ctx: &egui::Context) {
    let end = Instant::now() + Duration::from_secs(20);
    while state.job.is_some() || state.disc_job.is_some() || state.shots_job.is_some() {
        state.poll(ctx);
        assert!(Instant::now() < end, "the worker did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn originals(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for folder in ["duck/savestates", "duck/memcards"] {
        for entry in fs::read_dir(root.join(folder)).unwrap().flatten() {
            out.push((entry.path(), fs::read(entry.path()).unwrap()));
        }
    }
    out.sort();
    out
}

fn draw(scene: &mut Scene, width: f32) -> String {
    let mut texts = String::new();
    let state = &mut scene.state;
    let output = scene.ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 2400.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show(ui, state);
            });
        },
    );
    fn text(shape: &egui::epaint::Shape, output: &mut String) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                output.push_str(text.galley.text());
                output.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|shape| text(shape, output)),
            _ => {}
        }
    }
    for clipped in output.shapes {
        text(&clipped.shape, &mut texts);
    }
    texts
}

fn select(scene: &mut Scene, code: &str) -> GameSaves {
    let game = scene
        .state
        .games
        .iter()
        .find(|game| game.product_code.as_deref() == Some(code))
        .unwrap()
        .clone();
    scene.state.selected = Some(game.key());
    game
}

fn psx(id: i64, title: &str, path: &str) -> LibraryGame {
    LibraryGame {
        id,
        title: title.into(),
        path: path.into(),
        platform: CardPlatform::PlayStation,
        verified_codes: Vec::new(),
    }
}

#[test]
fn page_shows_saves_by_game_and_backs_up_and_exports_without_changing_them() {
    let mut scene = scene();
    let before = originals(&scene.root);
    scene
        .state
        .set_library(vec![psx(5, "Star Racer (Europe)", "/games/Star.chd")]);
    let ctx = scene.ctx.clone();
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.games.len(), 2);

    // Before the app has its library, no save is called unmatched.
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("Your library is not loaded") && !text.contains("Not matched to"));
    scene.state.library_known = true;

    let star = select(&mut scene, "SLES-03784");
    draw(&mut scene, 1300.0);
    wait(&mut scene.state, &ctx);
    for width in [1300.0, 700.0] {
        let text = draw(&mut scene, width);
        for expected in [
            "Star Racer (Europe)",
            "SLES-03784",
            "Emulator recorded this game file",
            "Open game",
            "Check the disc",
            "Back up everything here (1)",
            "Save states (1)",
            "Slot 2",
            "Made with Star.chd",
            "Export a copy",
        ] {
            assert!(
                text.contains(expected),
                "no {expected:?} at {width}:\n{text}"
            );
        }
    }
    assert!(matches!(
        scene.state.textures.values().next(),
        Some(Some(_))
    ));

    scene.state.act(&ctx, Act::BackUp(star.entries.clone()));
    wait(&mut scene.state, &ctx);
    assert!(
        matches!(&scene.state.message, Some((true, text)) if text.contains("1 verified backup")),
        "{:?}",
        scene.state.message
    );
    assert_eq!(
        scene.state.backups[0].title.as_deref(),
        Some("Star Racer (Europe)")
    );
    let backup = scene.state.backups[0].clone();
    scene.state.check_backup(&ctx, &backup);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.checks[&backup.location].contains("intact"));

    let card = select(&mut scene, "SLUS-00067");
    let text = draw(&mut scene, 1300.0);
    for expected in ["Not matched to a library game", "Export .mcs", "Test Save"] {
        assert!(text.contains(expected), "no {expected:?}:\n{text}");
    }
    scene.state.act(&ctx, Act::BackUp(card.entries.clone()));
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.card_backups.len(), 1);
    for (act, count) in [
        (Act::ExportOne(card.entries[0]), 1),
        (Act::ExportOne(star.entries[0]), 2),
        (
            Act::ExportWhole(scene.root.join("duck/memcards/game.mcd")),
            3,
        ),
    ] {
        scene.state.act(&ctx, act);
        wait(&mut scene.state, &ctx);
        assert!(
            matches!(&scene.state.message, Some((true, _))),
            "{:?}",
            scene.state.message
        );
        assert_eq!(
            fs::read_dir(scene.root.join("data/exports"))
                .unwrap()
                .count(),
            count
        );
    }
    scene.state.tab = Tab::Backups;
    assert!(draw(&mut scene, 1300.0).contains("Backups (2)"));
    scene.state.tab = Tab::Cards;
    assert!(draw(&mut scene, 1300.0).contains("game.mcd"));
    assert_eq!(originals(&scene.root), before);

    // Exporting into an emulator's own folder is refused, and says why.
    scene.state.folders.as_mut().unwrap().exports = scene.root.join("duck/savestates");
    scene.state.act(&ctx, Act::ExportOne(star.entries[0]));
    wait(&mut scene.state, &ctx);
    assert!(
        matches!(&scene.state.message, Some((false, text)) if text.contains("keeps its saves")),
        "{:?}",
        scene.state.message
    );
    assert_eq!(originals(&scene.root), before);
}

#[test]
fn a_link_is_remembered_and_a_damaged_list_is_never_replaced() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let file = scene.root.join("mine.chd");
    fs::write(&file, b"x").unwrap();
    let games = vec![psx(9, "Some Game", &file.to_string_lossy())];
    scene.state.set_library(games);
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let game = select(&mut scene, "SLUS-00067");
    let at = |state: &State| {
        state
            .games
            .iter()
            .position(|candidate| candidate.key() == game.key())
            .unwrap()
    };
    scene.state.link(&game, &file);
    let position = at(&scene.state);
    assert_eq!(scene.state.strength(position), Strength::ChosenByYou);
    assert_eq!(scene.state.title(position), "Some Game");
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let position = at(&scene.state);
    assert_eq!(scene.state.strength(position), Strength::ChosenByYou);
    // A file with no disc code in it confirms nothing.
    let candidate = scene.state.library_games[0].clone();
    scene
        .state
        .check_disc(&ctx, &candidate, game.product_code.clone());
    wait(&mut scene.state, &ctx);
    assert!(scene.state.disc_notes[&9].contains("could not be read"));
    assert_eq!(scene.state.strength(position), Strength::ChosenByYou);
    scene.state.unlink(&game);
    assert_eq!(scene.state.strength(position), Strength::NotInLibrary);

    let links = scene.root.join("data/links.json");
    fs::write(&links, b"damaged").unwrap();
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    scene.state.link(&game, &file);
    assert!(matches!(&scene.state.message, Some((false, _))));
    assert_eq!(fs::read(&links).unwrap(), b"damaged");
}

#[test]
fn a_card_alone_offers_to_find_check_or_link_its_game() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let retroarch = scene.root.join("retroarch");
    fs::create_dir_all(retroarch.join("playlists")).unwrap();
    let file = scene.root.join("renamed.chd");
    fs::write(&file, b"x").unwrap();
    scene.state.started = true;
    scene.state.library_known = true;
    scene
        .state
        .set_library(vec![psx(3, "Some Game (USA)", &file.to_string_lossy())]);
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let game = select(&mut scene, "SLUS-00067");
    assert!(draw(&mut scene, 1300.0).contains("Find the game…"));
    scene.state.linking = Some(game.key());
    scene.state.link_search = "some".into();
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("Check the disc") && text.contains("Link"));
    assert!(text.contains("renamed.chd"));
    scene.state.linking = None;

    fs::write(
        retroarch.join("playlists/Sony - PlayStation.lpl"),
        serde_json::json!({"items": [{"path": file, "crc32": "SLUS-00067|serial"}]}).to_string(),
    )
    .unwrap();
    scene.state.roots.as_mut().unwrap().retroarch_configs = vec![retroarch];
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let text = draw(&mut scene, 1300.0);
    for expected in [
        "Suggested, not confirmed",
        "Check the disc",
        "Find the game…",
    ] {
        assert!(text.contains(expected), "no {expected:?}:\n{text}");
    }
    let at = scene
        .state
        .games
        .iter()
        .position(|candidate| candidate.key() == game.key())
        .unwrap();
    assert!(!scene.state.strength(at).is_link());
}

#[test]
fn each_copy_shows_its_storage_and_a_check_names_the_exact_file() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let root = fs::canonicalize(&scene.root).unwrap();
    for folder in ["local", "mounted"] {
        fs::create_dir_all(root.join(folder)).unwrap();
        fs::write(root.join(folder).join("Star.chd"), b"x").unwrap();
    }
    scene.state.test_mounts = Some(Mounts::parse(
        format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - fuse FuseMount rw\n",
            root.join("mounted").display()
        )
        .as_bytes(),
    ));
    let local = psx(
        1,
        "Star Racer",
        &root.join("local/Star.chd").to_string_lossy(),
    );
    let mounted = psx(
        2,
        "Star Racer",
        &root.join("mounted/Star.chd").to_string_lossy(),
    );
    scene.state.started = true;
    scene.state.library_known = true;
    scene
        .state
        .set_library(vec![mounted.clone(), local.clone()]);
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    select(&mut scene, "SLES-03784");
    let text = draw(&mut scene, 1300.0);
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("no {needle:?}:\n{text}"))
    };
    assert!(at("local/Star.chd") < at("mounted/Star.chd"));
    at("Ratarmount / remote-backed");
    at("Check the disc (reads remote storage)");
    assert!(!text.contains("No local copy"));

    // The check says which file, and where; the page stays usable meanwhile.
    // The storage is checked again: here the real table disagrees.
    scene
        .state
        .check_disc(&ctx, &mounted, Some("SLES-03784".into()));
    assert!(scene.state.job.is_none());
    let busy = scene.state.disc_busy.clone().unwrap();
    assert!(busy.contains("mounted/Star.chd (Ratarmount / remote-backed)"));
    wait(&mut scene.state, &ctx);
    assert!(scene.state.disc_notes[&2].contains("mounted/Star.chd (Ratarmount"));
    assert!(scene.state.disc_notes[&2].contains("look again"));
    assert!(!scene.state.disc_notes.contains_key(&1));

    scene.state.set_library(vec![mounted]);
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("No local copy was found"), "{text}");
}

#[test]
fn search_and_filters_narrow_the_list_and_nothing_found_is_plain() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene
        .state
        .set_library(vec![psx(5, "Star Racer (Europe)", "/games/Star.chd")]);
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.visible().len(), 2);
    scene.state.search = "racer (eu".into();
    assert_eq!(scene.state.visible().len(), 1);
    scene.state.search = "slus-00067".into();
    assert_eq!(scene.state.visible().len(), 1);
    scene.state.search.clear();
    scene.state.link = LinkFilter::Linked;
    assert_eq!(scene.state.visible().len(), 1);
    scene.state.platform = PlatformFilter::Ps2;
    assert!(scene.state.visible().is_empty());
    assert!(draw(&mut scene, 1300.0).contains("No saves match"));

    scene.state.roots = Some(SearchRoots::default());
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert!(draw(&mut scene, 1300.0).contains("No saves yet"));
}
