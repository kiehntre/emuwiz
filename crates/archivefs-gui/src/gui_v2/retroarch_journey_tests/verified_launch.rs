//! A folder's guess at a game's system, confirmed by a current catalogue
//! match: no "Try once", truthful wording, and Play starts the game. Without
//! the match the same file still asks. Nothing about the game's system is
//! saved either way.
//!
//! The ordinary tests use a synthetic disk and the recording fake RetroArch.
//! [`a_real_verified_game_plays`] (ignored) matches a real game against its
//! real catalogue and plays it in a private copy of a native RetroArch.
use super::mounted_archive::{command, files, install_real, real_info};
use super::*;
use archivefs_core::dat::reaudit::{
    ReauditCatalogues, ReauditLimits, plan_first_matching_for, run_reaudit,
};
use archivefs_core::dat::sources as dats;

const CHILD: &str = "gui_v2::retroarch_journey_tests::verified_launch::child_entry";
const MARK: &str = "EMUWIZ_VERIFIED_LAUNCH_JOURNEY";
/// The real game file to copy and play, and the catalogue that lists it.
const REAL_PLAY: &str = "EMUWIZ_REAL_PLAY";
const REAL_DAT: &str = "EMUWIZ_REAL_DAT";
const SYSTEM: &str = "EMUWIZ_VERIFIED_LAUNCH_SYSTEM";
const FOLDER: &str = "EMUWIZ_VERIFIED_LAUNCH_FOLDER";
const CORE: &str = "EMUWIZ_VERIFIED_LAUNCH_CORE";
/// Where a real play leaves its screenshots.
const SHOTS: &str = "EMUWIZ_VERIFIED_LAUNCH_SHOTS";
const REAL: &str = "EMUWIZ_VERIFIED_LAUNCH_REAL";

struct Play {
    system: String,
    folder: String,
    core: String,
    game: Option<PathBuf>,
    dat: Option<PathBuf>,
    listed: bool,
}

impl Play {
    fn synthetic(listed: bool) -> Self {
        Self {
            system: "ZX Spectrum".into(),
            folder: "zxspectrum".into(),
            core: "fuse".into(),
            game: None,
            dat: None,
            listed,
        }
    }
}

fn only_game(root: &Path, folder: &str) -> PathBuf {
    let found: Vec<PathBuf> = fs::read_dir(root.join("collection").join(folder))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    found[0].clone()
}

fn run(play: &Play) {
    let owned = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(owned.path()).unwrap().join("profile");
    let fixture = VerifiedGameFixture::build_at(&root).unwrap();
    let folder = root.join("collection").join(&play.folder);
    fs::create_dir_all(&folder).unwrap();
    match &play.game {
        Some(game) => {
            fs::copy(game, folder.join(game.file_name().unwrap())).unwrap();
        }
        None => fs::write(folder.join("Synthetic (World).dsk"), [0x5A; 4096]).unwrap(),
    }
    let game = only_game(&root, &play.folder);
    let before = fs::read(&game).unwrap();
    let collection = root.join("collection");
    archivefs_core::add_source_folder_at(&fixture.config_path, &fixture.database_path, &collection)
        .unwrap();
    archivefs_core::scan_source_folder_at(
        &fixture.config_path,
        &fixture.database_path,
        &collection,
        "verified-launch-journey",
    )
    .unwrap();
    let dat = root.join("journey.dat");
    if let Some(real) = &play.dat {
        fs::copy(real, &dat).unwrap();
    } else {
        let hash = archivefs_core::identity_source::hashing::hash_file_reporting(
            &game,
            &archivefs_core::safe_read::TrustedRoots::none(),
            None,
            &|_| {},
        )
        .unwrap();
        let sha1 = if play.listed {
            hash.sha1
        } else {
            "0".repeat(40)
        };
        fs::write(
            &dat,
            format!(
                "<datafile><header><name>Sinclair ZX Spectrum - Games - [DSK]</name>\
                 <description>Sinclair ZX Spectrum - Games - [DSK]</description>\
                 <version>1</version><author>TOSEC</author></header>\
                 <game name=\"Synthetic\"><rom name=\"Synthetic.dsk\" size=\"{}\" \
                 sha1=\"{sha1}\"/></game></datafile>",
                before.len()
            ),
        )
        .unwrap();
    }
    let sources = fixture.config_dir.join("dat_sources.toml");
    let (mut registry, problems) = dats::DatSourceRegistry::from_config(
        &dats::load_dat_sources_config_from(&sources).unwrap(),
    );
    assert!(problems.is_empty(), "{problems:?}");
    let mut entry = dats::DatSourceEntry::new(
        "journey".into(),
        "Journey catalogue".into(),
        dat,
        dats::DatSourceKind::File,
    );
    entry.platform = Some(play.system.clone());
    let (checked, expected) = dats::validate_dat_source(&entry, Default::default());
    archivefs_core::Database::open_or_create(&fixture.database_path)
        .unwrap()
        .persist_validated_dat_inventory(&checked, &expected)
        .unwrap();
    entry.health = checked.to_health(&entry.path, entry.kind);
    registry.add(entry).unwrap();
    dats::save_dat_sources_config_to(&sources, &registry.to_config()).unwrap();

    let fake = fixture.fake_retroarch("mGBA").unwrap();
    let mut settings = fs::read_to_string(&fake.config).unwrap();
    if play.game.is_some() {
        install_real(&root, &fake, &play.core, &mut settings);
        real_info(&fake, &play.core);
    } else {
        archivefs_core::verified_game_fixture::compile_stub_core(
            &fake.cores_dir.join("fuse_libretro.so"),
            "Fuse",
        )
        .unwrap();
        fs::write(
            fake.root.join("info/fuse.info"),
            "display_name = \"Sinclair - ZX Spectrum (Fuse)\"\n\
             systemname = \"ZX Spectrum (various)\"\n\
             supported_extensions = \"tzx|tap|z80|rzx|scl|trd|dsk|dck|sna|szx|zip\"\n\
             database = \"Sinclair - ZX Spectrum\"\n",
        )
        .unwrap();
    }
    fs::write(&fake.config, settings).unwrap();

    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", CHILD, "--nocapture", "--test-threads=1"])
        .env_clear()
        .envs(fixture.child_environment())
        .env("EMUWIZ_TEST_REAL_ENVIRONMENT", "1")
        .env("RUST_MIN_STACK", "8388608")
        .env("XDG_CONFIG_HOME", root.join("retroarch/config"))
        .env("PATH", root.join("retroarch/bin"))
        .env(ROOT, &root)
        .env(MARK, if play.listed { "listed" } else { "unlisted" })
        .env(SYSTEM, &play.system)
        .env(FOLDER, &play.folder)
        .env(CORE, &play.core);
    if play.game.is_some() {
        child
            .env(REAL, "1")
            .env("DISPLAY", std::env::var_os("DISPLAY").unwrap());
        if let Some(shots) = std::env::var_os(SHOTS) {
            child.env(SHOTS, shots);
        }
    }
    let output = child.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() && text.contains("journey verified-launch: ok"),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{text}");
    assert_eq!(fs::read(&game).unwrap(), before, "the game file changed");
}

#[test]
fn a_verified_match_replaces_the_prompt_and_the_game_is_handed_over() {
    run(&Play::synthetic(true));
}

#[test]
fn the_same_file_without_a_match_still_asks() {
    run(&Play::synthetic(false));
}

/// Opt-in, in the real-play sandbox with a private X display.
#[test]
#[ignore = "real RetroArch: needs EMUWIZ_REAL_PLAY, EMUWIZ_REAL_DAT and a private DISPLAY"]
fn a_real_verified_game_plays() {
    let env = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
    run(&Play {
        system: env(SYSTEM),
        folder: env(FOLDER),
        core: env(CORE),
        game: Some(env(REAL_PLAY).into()),
        dat: Some(env(REAL_DAT).into()),
        listed: true,
    });
}

#[test]
fn child_entry() {
    let Ok(mark) = std::env::var(MARK) else {
        return;
    };
    let listed = mark == "listed";
    let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
    let system = std::env::var(SYSTEM).unwrap();
    let game_path = only_game(&root, &std::env::var(FOLDER).unwrap());
    let fixture = VerifiedGameFixture::reopen(&root).unwrap();

    // The production matching route, on this profile's own database.
    let catalogues = ReauditCatalogues::load_default().unwrap();
    let plan = plan_first_matching_for(
        &fixture.database_path,
        &catalogues.configured(),
        &|platform| catalogues.for_platform(platform),
        &|id| catalogues.resolve(id),
        archivefs_core::canonical_platform_for_alias(&system),
    )
    .unwrap();
    let trusted = archivefs_core::safe_read::TrustedRoots::from_config(
        &archivefs_core::Config::load_default().unwrap(),
    );
    let report = run_reaudit(
        &fixture.database_path,
        &plan.plan,
        &|id| catalogues.resolve(id),
        &trusted,
        &std::sync::atomic::AtomicBool::new(false),
        ReauditLimits::default(),
        &|_| {},
    )
    .unwrap();
    println!(
        "matching: {} verified, {} no match",
        report.verified, report.no_match
    );
    assert_eq!(report.verified, usize::from(listed), "{report:?}");
    let system_source = || {
        let connection = rusqlite::Connection::open(&fixture.database_path).unwrap();
        connection
            .query_row(
                "SELECT p.source FROM platform_assignments p JOIN archives a ON a.id = p.archive_id \
                 WHERE p.is_current = 1 AND a.absolute_path_cached = ?1",
                [std::os::unix::ffi::OsStrExt::as_bytes(game_path.as_os_str())],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    assert_eq!(system_source(), "folder_alias");

    let context = eframe::egui::Context::default();
    context.style_mut(|style| style.animation_time = 0.0);
    let mut app = super::super::tests::fixture(&context);
    app.simple.enabled = true;
    app.library = Arc::new(super::super::verified_game_fixture_tests::load(&fixture));
    let entry = app
        .library
        .games
        .iter()
        .find(|game| game.archive.absolute_path == game_path)
        .expect("the game is in the Library");
    assert_eq!(entry.dat_exact.is_some(), listed);
    let game = entry.archive.id;
    app.router.current = Route::Task {
        section: Section::Launch,
        game,
    };
    let mut blue = Blue {
        context,
        app,
        game,
        last: Vec::new(),
        seen: Vec::new(),
    };
    blue.paint();
    if !listed {
        blue.wait_until(|b| b.shown("Try once as"), 60);
        assert!(!blue.shown(PLAY));
        println!("journey verified-launch: ok");
        return;
    }
    blue.wait_until(|b| b.shown("Launch recipe"), 60);
    assert!(!blue.saw("Try once as"), "{:?}", blue.seen);
    assert!(!blue.saw("Game not identified"), "{:?}", blue.seen);
    println!(
        "wording: verified by a catalogue shown = {}",
        blue.saw("Verified by a catalogue")
    );
    blue.guard_executables(&root);
    blue.click(PLAY);
    if std::env::var_os(REAL).is_none() {
        let recorded = root.join("retroarch/record/args.txt");
        blue.wait_until(|_| recorded.exists(), 45);
        let args = fs::read_to_string(&recorded).unwrap();
        assert!(
            args.lines().any(|arg| Path::new(arg) == game_path),
            "the game is handed over: {args}"
        );
    } else {
        blue.wait_until(|b| b.shown("Stop RetroArch"), 45);
        let until = Instant::now() + Duration::from_secs(25);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
            blue.paint();
        }
        assert!(blue.shown("Stop RetroArch"), "RetroArch is still running");
        command("SCREENSHOT");
        std::thread::sleep(Duration::from_secs(3));
        let shots = files(&root.join("shots"));
        println!("screenshots: {shots:?}");
        assert!(!shots.is_empty(), "RetroArch drew a frame");
        if let Some(keep) = std::env::var_os(SHOTS).map(PathBuf::from) {
            for (name, _) in &shots {
                fs::copy(root.join("shots").join(name), keep.join(name)).unwrap();
            }
        }
        command("QUIT");
        std::thread::sleep(Duration::from_millis(500));
        command("QUIT");
        blue.wait_until(|b| !b.shown("Stop RetroArch"), 45);
    }
    for _ in 0..5 {
        blue.paint();
    }
    assert!(!blue.saw("could not be launched"), "{:?}", blue.seen);
    assert_eq!(system_source(), "folder_alias", "playing saved no system");
    println!("journey verified-launch: ok");
}
