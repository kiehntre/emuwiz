//! Play of a zipped home-computer game through Blue: the emulator is handed a
//! copy kept in EmuWiz's data folder, the same one next time, and the ZIP is
//! unchanged.
//!
//! The ordinary tests use synthetic games and the recording fake RetroArch.
//! [`a_real_game_keeps_its_save`] (ignored) plays a real game twice with a
//! private copy of a native RetroArch, pressing the keys it is given.
use super::mounted_archive::{command, files, install_real, real_info, tools};
use super::*;

const CHILD: &str = "gui_v2::retroarch_journey_tests::working_copy::child_entry";
const MARK: &str = "EMUWIZ_WORKING_COPY_JOURNEY";
const CASE: &str = "EMUWIZ_WORKING_COPY_CASE";
/// An archive to play for real: a copy is played, never this file.
const REAL_PLAY: &str = "EMUWIZ_REAL_PLAY";
/// Folder of BIOS files, subfolders included.
const REAL_BIOS: &str = "EMUWIZ_REAL_BIOS";
/// Where a real play leaves its screenshots.
const REAL_KEEP: &str = "EMUWIZ_REAL_KEEP";
/// `true` or `false`: RetroArch's `global_core_options` for a real PC-8801 play.
const REAL_GLOBAL_OPTIONS: &str = "EMUWIZ_REAL_GLOBAL_OPTIONS";
/// What to do in each play: `w<seconds>` waits, `s` takes a screenshot,
/// `+key` holds and `-key` releases an X key, anything else is an X key
/// pressed once (`k:` before a key of those names).
const REAL_KEYS: [&str; 2] = ["EMUWIZ_REAL_KEYS_1", "EMUWIZ_REAL_KEYS_2"];

struct Case {
    folder: &'static str,
    system: &'static str,
    core: &'static str,
    core_name: &'static str,
    info: &'static str,
    members: &'static [&'static str],
    /// What RetroArch is started with, inside the kept folder.
    started: &'static str,
}

const CASES: [Case; 4] = [
    Case {
        folder: "msx",
        system: "MSX",
        core: "fmsx",
        core_name: "fMSX",
        info: "display_name = \"Microsoft - MSX (fMSX)\"\nsystemname = \"MSX\"\n\
               supported_extensions = \"rom|mx1|mx2|dsk|fdi|cas|m3u\"\n\
               database = \"Microsoft - MSX|Microsoft - MSX2\"\n",
        members: &["Synthetic (Japan).rom"],
        started: "Synthetic (Japan).rom",
    },
    Case {
        folder: "c64",
        system: "Commodore 64",
        core: "vice_x64sc",
        core_name: "VICE x64sc",
        info: "display_name = \"Commodore - C64 (VICE x64sc, accurate)\"\nsystemname = \"C64\"\n\
               supported_extensions = \"d64|t64|tap|prg|crt|zip|m3u\"\n\
               database = \"Commodore - 64\"\n",
        members: &["Synthetic (World).crt"],
        started: "Synthetic (World).crt",
    },
    Case {
        folder: "x68000",
        system: "Sharp X68000",
        core: "px68k",
        core_name: "PX68k",
        info: "display_name = \"Sharp - X68000 (PX68k)\"\nsystemname = \"Sharp X68000\"\n\
               supported_extensions = \"dim|img|d88|88d|hdm|dup|2hd|xdf|hdf|cmd|m3u\"\n\
               database = \"Sharp - X68000\"\n",
        members: &[
            "alts/Synthetic (Disk B) [Alt 1].hdm",
            "Synthetic (Disk B).hdm",
            "Synthetic (Disk A).hdm",
        ],
        started: "Synthetic (Disk A).m3u",
    },
    Case {
        folder: "pc-8801",
        system: "NEC PC-8801",
        core: "quasi88",
        core_name: "QUASI88",
        info: "display_name = \"NEC - PC-8000 / PC-8800 series (QUASI88)\"\n\
               systemname = \"PC-8000 / PC-8800 series\"\n\
               supported_extensions = \"d88|u88|m3u\"\n\
               database = \"NEC - PC-8001 - PC-8801\"\n",
        members: &["Synthetic (User disk).d88", "Synthetic (Disk A).d88"],
        started: "Synthetic (Disk A).m3u",
    },
];

fn write_zip(path: &Path, case: &Case) {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for member in case.members {
        let mut bytes = vec![0x41u8; 16_464];
        if member.ends_with(".crt") {
            bytes[..16].copy_from_slice(b"C64 CARTRIDGE   ");
        }
        bytes.extend_from_slice(member.as_bytes());
        writer
            .start_file(*member, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap();
}

const WRITES_OFF: &str = "q88_save_to_disk_image = \"disabled\"\n";

fn core_options(config: &Path, global: bool) -> PathBuf {
    config.parent().unwrap().join(if global {
        "retroarch-core-options.cfg"
    } else {
        "config/QUASI88/QUASI88.opt"
    })
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_tree(&path, &target);
        } else {
            fs::copy(path, target).unwrap();
        }
    }
}

fn archive_path(case: &Case, root: &Path) -> PathBuf {
    fs::read_dir(root.join("collection").join(case.folder))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
}

fn kept_folder(root: &Path) -> PathBuf {
    find_folder(
        root,
        archivefs_core::launch::game_working_copy::WORKING_COPY_DIR,
    )
    .expect("EmuWiz keeps a copy in its data folder")
}

fn find_folder(dir: &Path, name: &str) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if !path.is_dir() || path.is_symlink() {
            None
        } else if entry.file_name() == name {
            Some(path)
        } else {
            find_folder(&path, name)
        }
    })
}

fn run(index: usize, real: Option<&Path>) {
    let case = &CASES[index];
    let owned = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(owned.path()).unwrap().join("profile");
    let fixture = VerifiedGameFixture::build_at(&root).unwrap();
    let collection = root.join("collection");
    let folder = collection.join(case.folder);
    fs::create_dir_all(&folder).unwrap();
    match real {
        Some(real) => {
            fs::copy(real, folder.join(real.file_name().unwrap())).unwrap();
        }
        None => write_zip(&folder.join("Synthetic (World).zip"), case),
    }
    archivefs_core::add_source_folder_at(&fixture.config_path, &fixture.database_path, &collection)
        .unwrap();
    archivefs_core::scan_source_folder_at(
        &fixture.config_path,
        &fixture.database_path,
        &collection,
        "working-copy-journey",
    )
    .unwrap();
    let fake = fixture.fake_retroarch("mGBA").unwrap();
    if real.is_some_and(|game| game.extension().is_some_and(|e| e == "7z")) {
        let tools = tools().expect("a 7z needs ratarmount");
        let config = fs::read_to_string(&fixture.config_path).unwrap();
        fs::write(
            &fixture.config_path,
            config.replace(
                "ratarmount_bin = \"ratarmount\"",
                &format!("ratarmount_bin = \"{}\"", tools.ratarmount.display()),
            ),
        )
        .unwrap();
        std::os::unix::fs::symlink(&tools.fusermount, root.join("retroarch/bin/fusermount3"))
            .unwrap();
    }
    let mut settings = fs::read_to_string(&fake.config).unwrap();
    let global = std::env::var(REAL_GLOBAL_OPTIONS)
        .ok()
        .filter(|_| real.is_some() && case.core == "quasi88");
    if let Some(value) = &global {
        assert!(value == "true" || value == "false", "{value}");
        settings.push_str(&format!("global_core_options = \"{value}\"\n"));
    }
    let global = global.as_deref() == Some("true");
    if real.is_some() {
        install_real(&root, &fake, case.core, &mut settings);
        real_info(&fake, case.core);
        // Keys go to the emulated computer, not to RetroArch's shortcuts.
        for name in [
            "player1_a",
            "player1_b",
            "player1_x",
            "player1_y",
            "player1_start",
            "player1_select",
            "save_state",
            "load_state",
            "menu_toggle",
            "screenshot",
            "fps_toggle",
            "pause_toggle",
            "reset",
            "hold_fast_forward",
            "toggle_fast_forward",
            "rewind",
            "audio_mute",
            "exit_emulator",
            "game_focus_toggle",
            "desktop_menu_toggle",
            "toggle_fullscreen",
            "shader_next",
            "shader_prev",
            "cheat_toggle",
            "frame_advance",
            "movie_record_toggle",
            "state_slot_increase",
            "state_slot_decrease",
            "grab_mouse_toggle",
        ] {
            settings.push_str(&format!("input_{name} = \"nul\"\n"));
        }
        // The pad buttons some cores change disks with.
        settings.push_str("input_player1_l = \"num7\"\ninput_player1_r = \"num8\"\n");
    } else {
        let core = fake.cores_dir.join(format!("{}_libretro.so", case.core));
        archivefs_core::verified_game_fixture::compile_stub_core(&core, case.core_name).unwrap();
        fs::write(
            fake.root.join(format!("info/{}.info", case.core)),
            case.info,
        )
        .unwrap();
    }
    fs::write(&fake.config, settings).unwrap();
    if case.core == "quasi88" {
        // Off for the core, as on a careful person's machine: EmuWiz turns it
        // on for the kept copy alone.
        let options = core_options(&fake.config, global);
        fs::create_dir_all(options.parent().unwrap()).unwrap();
        fs::write(options, WRITES_OFF).unwrap();
    }
    if let Some(bios) = real.and_then(|_| std::env::var_os(REAL_BIOS)) {
        copy_tree(Path::new(&bios), &root.join("retroarch/system"));
    }

    let archive = archive_path(case, &root);
    let before = fs::read(&archive).unwrap();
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
        .env(MARK, "1")
        .env(CASE, index.to_string());
    if real.is_some() {
        child.env("DISPLAY", std::env::var_os("DISPLAY").unwrap());
        for name in [
            REAL_KEEP,
            REAL_KEYS[0],
            REAL_KEYS[1],
            "LIBGL_ALWAYS_SOFTWARE",
        ]
        .into_iter()
        .chain([
            "__GLX_VENDOR_LIBRARY_NAME",
            "__EGL_VENDOR_LIBRARY_FILENAMES",
        ]) {
            if let Some(value) = std::env::var_os(name) {
                child.env(name, value);
            }
        }
    }
    let output = child.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() && text.contains("journey working-copy: ok"),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{text}");
    if real.is_some() {
        let settings = fs::read_to_string(&fake.config).unwrap();
        let log = fs::read_to_string(root.join("logs/retroarch.log")).unwrap_or_default();
        for line in settings
            .lines()
            .filter(|line| line.starts_with("global_core_options"))
            .chain(
                log.lines()
                    .filter(|line| line.to_lowercase().contains("options")),
            )
        {
            println!("{line}");
        }
    }
    assert_eq!(fs::read(&archive).unwrap(), before, "the archive changed");
    if case.core == "quasi88" {
        let options = core_options(&fake.config, global);
        let shared = fs::read_to_string(&options).unwrap();
        assert!(shared.contains(WRITES_OFF.trim()), "{shared}");
        let kept = fs::read_dir(fake.config.parent().unwrap().join("config/QUASI88"))
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .filter(|text| text.contains("q88_save_to_disk_image = \"enabled\""))
            .count();
        assert_eq!(kept, 1, "writes are on for the kept copy alone");
    }
    assert_eq!(
        fs::read_dir(archive.parent().unwrap()).unwrap().count(),
        1,
        "nothing was written beside the archive"
    );
}

#[test]
fn a_zipped_msx_cartridge_plays_from_its_kept_copy() {
    run(0, None);
}

#[test]
fn a_zipped_c64_cartridge_plays_from_its_kept_copy() {
    run(1, None);
}

#[test]
fn a_zipped_x68000_disk_set_plays_from_its_kept_copy() {
    run(2, None);
}

#[test]
fn a_zipped_pc8801_disk_set_plays_from_its_kept_copy() {
    run(3, None);
}

/// Opt-in: `EMUWIZ_REAL_PLAY=<game.zip>`, `EMUWIZ_WORKING_COPY_CASE=<n>`,
/// key scripts and a private X display.
#[test]
#[ignore = "real RetroArch: needs EMUWIZ_REAL_PLAY and a private DISPLAY"]
fn a_real_game_keeps_its_save() {
    let game = PathBuf::from(std::env::var_os(REAL_PLAY).expect("EMUWIZ_REAL_PLAY"));
    let index = std::env::var(CASE).map_or(0, |index| index.parse().unwrap());
    run(index, Some(&game));
}

#[test]
fn child_entry() {
    let Some(root) = std::env::var_os(MARK).and_then(|_| std::env::var_os(ROOT)) else {
        return;
    };
    let root = PathBuf::from(root);
    let case = &CASES[std::env::var(CASE).unwrap().parse::<usize>().unwrap()];
    let real = std::env::var_os(REAL_KEYS[0]).is_some();
    let fixture = VerifiedGameFixture::reopen(&root).unwrap();
    let archive = archive_path(case, &root);
    let recorded = root.join("retroarch/record/args.txt");
    let mut handed = Vec::new();
    for play in 0..2 {
        let mut blue = open(&fixture, &archive);
        start(&mut blue, case, &root);
        if real {
            play_for_real(&mut blue, &root, play);
        } else {
            blue.wait_until(|_| recorded.exists(), 45);
            let args = fs::read_to_string(&recorded).unwrap();
            let kept = kept_folder(&root);
            let started = args
                .lines()
                .find(|arg| arg.ends_with(case.started))
                .unwrap_or_else(|| panic!("the kept game is handed over: {args}"));
            assert!(Path::new(started).starts_with(&kept), "{args}");
            assert!(!args.contains(".zip"), "{args}");
            handed.push(started.to_string());
            fs::remove_file(&recorded).unwrap();
            // A save the game wrote must still be there for the second play.
            let save = Path::new(started).with_file_name("save");
            match play {
                0 => fs::write(save, "progress").unwrap(),
                _ => assert_eq!(fs::read_to_string(save).unwrap(), "progress"),
            }
        }
        for _ in 0..5 {
            blue.paint();
        }
        assert!(!blue.saw("could not be launched"), "{:?}", blue.seen);
    }
    if !real {
        assert_eq!(handed[0], handed[1], "the same copy both times");
    }
    println!("journey working-copy: ok");
}

/// A freshly started Blue, showing the game.
fn open(fixture: &VerifiedGameFixture, archive: &Path) -> Blue {
    let context = eframe::egui::Context::default();
    context.style_mut(|style| style.animation_time = 0.0);
    let mut app = super::super::tests::fixture(&context);
    app.simple.enabled = true;
    app.library = Arc::new(super::super::verified_game_fixture_tests::load(fixture));
    let game = app
        .library
        .games
        .iter()
        .find(|game| game.archive.absolute_path == archive)
        .expect("the archive is in the Library")
        .archive
        .id;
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
    blue
}

fn start(blue: &mut Blue, case: &Case, root: &Path) {
    let try_once = format!("Try once as {}", case.system);
    blue.wait_until(|b| b.shown(&try_once) || b.shown(PLAY), 60);
    blue.guard_executables(root);
    if !blue.shown(PLAY) {
        blue.click(&try_once);
    }
    blue.wait_until(|b| b.shown(PLAY), 60);
    blue.guard_executables(root);
    blue.click(PLAY);
}

fn play_for_real(blue: &mut Blue, root: &Path, play: usize) {
    blue.wait_until(|b| b.shown("Stop RetroArch"), 45);
    let keep = PathBuf::from(std::env::var_os(REAL_KEEP).expect("EMUWIZ_REAL_KEEP"));
    let mut shot = 0;
    for step in std::env::var(REAL_KEYS[play]).unwrap().split_whitespace() {
        if step == "s" {
            shot += 1;
            let target = keep.join(format!("play{}-{shot}.png", play + 1));
            let taken = Command::new("/usr/bin/import")
                .args(["-window", "root"])
                .arg(target)
                .status()
                .unwrap();
            assert!(taken.success());
        } else if let Some(seconds) = step.strip_prefix('w').and_then(|s| s.parse::<f64>().ok()) {
            let until = Instant::now() + Duration::from_secs_f64(seconds);
            while Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
                blue.paint();
            }
        } else {
            let (key, actions): (&str, &[&str]) =
                match (step.strip_prefix('+'), step.strip_prefix('-')) {
                    (Some(key), _) => (key, &["keydown"]),
                    (_, Some(key)) => (key, &["keyup"]),
                    _ => (
                        step.strip_prefix("k:").unwrap_or(step),
                        &["keydown", "keyup"],
                    ),
                };
            for action in actions {
                Command::new("/usr/bin/xdotool")
                    .args([*action, key])
                    .status()
                    .unwrap();
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    command("QUIT");
    std::thread::sleep(Duration::from_millis(500));
    command("QUIT");
    // A one-off try goes back to the question once the game has ended.
    blue.wait_until(|b| !b.shown("Stop RetroArch"), 45);
    let kept = kept_folder(root);
    println!("play {} kept files: {:?}", play + 1, files(&kept));
    let sums = Command::new("/usr/bin/find")
        .arg(&kept)
        .args(["-type", "f", "-exec", "/usr/bin/sha256sum", "{}", "+"])
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&sums.stdout));
}
