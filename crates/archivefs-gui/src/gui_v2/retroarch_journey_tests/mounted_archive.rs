//! Play from inside an archive, through Blue itself: a 7z in a Sega 32X folder
//! is offered for a try, Play mounts it read-only and hands RetroArch the game
//! inside, and the mount is gone after exit. Nothing is unpacked and the
//! archive is unchanged.
//!
//! The ordinary test uses a synthetic ROM and the recording fake RetroArch.
//! [`a_real_game_plays_from_a_mounted_archive`] (ignored) does the same with
//! a real game and a private copy of a native RetroArch. Both need ratarmount
//! and are skipped without it.
use super::*;

const CHILD: &str = "gui_v2::retroarch_journey_tests::mounted_archive::child_entry";
const MARK: &str = "EMUWIZ_MOUNTED_ARCHIVE_JOURNEY";
/// Set when the profile's game already has a system the person chose.
const CHOSEN: &str = "EMUWIZ_MOUNTED_ARCHIVE_CHOSEN";
const REAL: &str = "EMUWIZ_MOUNTED_ARCHIVE_REAL";
/// Folder of BIOS files a real play needs (copied into the profile).
const REAL_BIOS: &str = "EMUWIZ_REAL_BIOS";
/// An archive to play for real: a copy is played, never this file. Screenshots
/// are left beside it.
const REAL_PLAY: &str = "EMUWIZ_REAL_PLAY";
const CASE: &str = "EMUWIZ_MOUNTED_ARCHIVE_CASE";

/// One system's game inside a 7z.
struct Case {
    folder: &'static str,
    system: &'static str,
    member: &'static str,
    core: &'static str,
    core_name: &'static str,
    info: &'static str,
}

const CASES: [Case; 5] = [
    Case {
        folder: "sega32x",
        system: "Sega 32X",
        member: "Synthetic (World).32x",
        core: "picodrive",
        core_name: "PicoDrive",
        info: "display_name = \"Sega - MS/GG/MD/CD/32X (PicoDrive)\"\n\
               systemname = \"Sega 8/16-bit + 32X\"\n\
               supported_extensions = \"bin|gen|smd|md|32x|cue|iso\"\ndatabase = \"Sega - 32X\"\n",
    },
    Case {
        folder: "zxspectrum",
        system: "ZX Spectrum",
        member: "Synthetic (World).tap",
        core: "fuse",
        core_name: "Fuse",
        info: ZX_INFO,
    },
    Case {
        folder: "zxspectrum",
        system: "ZX Spectrum",
        member: "Synthetic (World).z80",
        core: "fuse",
        core_name: "Fuse",
        info: ZX_INFO,
    },
    // Appended below so the case numbers real plays use stay as they were.
    // A zipped cue/bin disc: real play only, with the owner's own BIOS.
    Case {
        folder: "saturn",
        system: "Sega Saturn",
        member: "",
        core: "mednafen_saturn",
        core_name: "Beetle Saturn",
        info: "display_name = \"Sega - Saturn (Beetle Saturn)\"\nsystemname = \"Saturn\"\n\
               supported_extensions = \"ccd|chd|cue|toc|m3u\"\ndatabase = \"Sega - Saturn\"\n",
    },
    // A container other systems' tapes use too: still a try.
    Case {
        folder: "zxspectrum",
        system: "ZX Spectrum",
        member: "Synthetic (World).tzx",
        core: "fuse",
        core_name: "Fuse",
        info: ZX_INFO,
    },
];

const ZX_INFO: &str = "display_name = \"Sinclair - ZX Spectrum (Fuse)\"\n\
     systemname = \"ZX Spectrum (various)\"\n\
     supported_extensions = \"tzx|tap|z80|rzx|scl|trd|dsk|dck|sna|szx|zip\"\n\
     database = \"Sinclair - ZX Spectrum\"\n";

impl Case {
    /// The game inside is itself media of its system: a valid Spectrum tape
    /// or snapshot needs no confirmation of the folder's guess.
    fn shows_system(&self) -> bool {
        self.system == "ZX Spectrum" && !self.member.ends_with(".tzx")
    }

    fn bytes(&self) -> Vec<u8> {
        use archivefs_core::synthetic_media::{zx_tap, zx_tzx, zx_z80_v1};
        match self.member.rsplit('.').next() {
            Some("tap") => zx_tap(),
            Some("z80") => zx_z80_v1(),
            Some("tzx") => zx_tzx(),
            _ => {
                let mut bytes = vec![0x5A; 4096];
                bytes[0x100..0x110].copy_from_slice(b"SEGA 32X        ");
                bytes
            }
        }
    }
}

fn tool(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

pub(super) struct Tools {
    pub(super) ratarmount: PathBuf,
    pub(super) fusermount: PathBuf,
    sevenzip: PathBuf,
}

pub(super) fn tools() -> Option<Tools> {
    let found = Path::new("/dev/fuse")
        .exists()
        .then_some(())
        .and_then(|()| {
            Some(Tools {
                ratarmount: tool("ratarmount")?,
                fusermount: tool("fusermount3")?,
                sevenzip: tool("7z")?,
            })
        });
    if found.is_none() {
        eprintln!("skipped: ratarmount, fusermount3, 7z or /dev/fuse unavailable");
    }
    found
}

fn archive_path(case: &Case, root: &Path) -> PathBuf {
    let folder = root.join("collection").join(case.folder);
    fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "7z" || e == "zip"))
        .expect("the archive is in its folder")
}

/// Puts the machine's own RetroArch and one core in the profile, with a
/// private display, no sound, no input devices and its own folders.
pub(super) fn install_real(root: &Path, fake: &FakeRetroArch, core: &str, settings: &mut String) {
    fs::copy(
        format!("/usr/lib/x86_64-linux-gnu/libretro/{core}_libretro.so"),
        fake.cores_dir.join(format!("{core}_libretro.so")),
    )
    .unwrap();
    fs::remove_file(&fake.executable).unwrap();
    fs::copy("/usr/games/retroarch", &fake.executable).unwrap();
    *settings = settings.replace("video_driver = \"vulkan\"", "video_driver = \"gl\"");
    fs::create_dir_all(root.join("shots")).unwrap();
    settings.push_str(&format!(
        "audio_driver = \"null\"\ninput_driver = \"x\"\ninput_joypad_driver = \"null\"\n\
         input_autodetect_enable = \"false\"\npause_nonactive = \"false\"\n\
         network_cmd_enable = \"true\"\nnetwork_cmd_port = \"55399\"\n\
         content_history_path = \"{0}/history.lpl\"\nscreenshot_directory = \"{0}/shots\"\n\
         video_threaded = \"false\"\nmenu_driver = \"rgui\"\n\
         cache_directory = \"{0}/unpacked\"\n",
        root.display()
    ));
    fs::create_dir_all(root.join("unpacked")).unwrap();
    let logs = root.join("logs");
    fs::create_dir_all(&logs).unwrap();
    settings.push_str(&format!(
        "log_to_file = \"true\"\nlog_to_file_timestamp = \"false\"\nlog_dir = \"{}\"\n",
        logs.display()
    ));
    let system = root.join("retroarch/system");
    fs::create_dir_all(&system).unwrap();
    settings.push_str(&format!("system_directory = \"{}\"\n", system.display()));
    if let Some(bios) = std::env::var_os(REAL_BIOS) {
        for entry in fs::read_dir(bios).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_file() {
                fs::copy(entry.path(), system.join(entry.file_name())).unwrap();
            }
        }
    }
}

pub(super) fn real_info(fake: &FakeRetroArch, core: &str) {
    let system = format!("/usr/share/libretro/info/{core}_libretro.info");
    for name in [format!("{core}_libretro.info"), format!("{core}.info")] {
        fs::copy(&system, fake.root.join("info").join(name)).unwrap();
    }
}

fn profile(case: &Case, root: &Path, tools: &Tools, real: Option<&Path>) -> VerifiedGameFixture {
    let fixture = VerifiedGameFixture::build_at(root).unwrap();
    let folder = root.join("collection").join(case.folder);
    fs::create_dir_all(&folder).unwrap();
    if let Some(real) = real {
        fs::copy(real, folder.join(real.file_name().unwrap())).unwrap();
    } else {
        let rom = root.join(case.member);
        fs::write(&rom, case.bytes()).unwrap();
        let packed = Command::new(&tools.sevenzip)
            .args(["a", "-mhc=off", "-bso0"])
            .arg(folder.join("Synthetic (World).7z"))
            .arg(&rom)
            .status()
            .unwrap();
        assert!(packed.success());
        fs::remove_file(rom).unwrap();
    }
    let collection = root.join("collection");
    archivefs_core::add_source_folder_at(&fixture.config_path, &fixture.database_path, &collection)
        .unwrap();
    archivefs_core::scan_source_folder_at(
        &fixture.config_path,
        &fixture.database_path,
        &collection,
        "mounted-archive-journey",
    )
    .unwrap();
    let config = fs::read_to_string(&fixture.config_path).unwrap();
    assert!(config.contains("ratarmount_bin = \"ratarmount\""));
    fs::write(
        &fixture.config_path,
        config.replace(
            "ratarmount_bin = \"ratarmount\"",
            &format!("ratarmount_bin = \"{}\"", tools.ratarmount.display()),
        ),
    )
    .unwrap();

    let fake = fixture.fake_retroarch("mGBA").unwrap();
    // The journey's PATH is this one folder; unmounting needs its tool there.
    std::os::unix::fs::symlink(&tools.fusermount, root.join("retroarch/bin/fusermount3")).unwrap();
    let core = fake.cores_dir.join(format!("{}_libretro.so", case.core));
    let mut settings = fs::read_to_string(&fake.config).unwrap();
    if real.is_some() {
        install_real(root, &fake, case.core, &mut settings);
    } else {
        archivefs_core::verified_game_fixture::compile_stub_core(&core, case.core_name).unwrap();
    }
    fs::write(&fake.config, settings).unwrap();
    let info = fake.root.join(format!("info/{}.info", case.core));
    if real.is_some() {
        real_info(&fake, case.core);
    } else {
        fs::write(info, case.info).unwrap();
    }
    fixture
}

/// Live play mounts of this journey alone.
fn play_mounts() -> Vec<String> {
    let own = std::env::temp_dir().join(archivefs_core::archive_mount_stage::MOUNT_PREFIX);
    fs::read_to_string("/proc/self/mountinfo")
        .unwrap()
        .lines()
        .filter(|line| line.contains(own.to_str().unwrap()))
        .map(str::to_string)
        .collect()
}

fn run(index: usize, real: Option<&Path>) {
    run_with(index, real, false);
}

fn run_with(index: usize, real: Option<&Path>, chosen: bool) {
    let case = &CASES[index];
    let Some(tools) = tools() else { return };
    let owned = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(owned.path()).unwrap().join("profile");
    let fixture = profile(case, &root, &tools, real);
    let archive = archive_path(case, &root);
    if chosen {
        let mut db = archivefs_core::Database::open_or_create(&fixture.database_path).unwrap();
        let id = db
            .find_archive_id_by_absolute_path(&archive)
            .unwrap()
            .unwrap();
        db.set_manual_platform_for_archives(&[id], case.system)
            .unwrap();
    }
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
    if chosen {
        child.env(CHOSEN, "1");
    }
    if let Some(real) = real {
        child
            .env(REAL, real.parent().unwrap())
            .env("DISPLAY", std::env::var_os("DISPLAY").unwrap());
    }
    let output = child.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() && text.contains("journey mounted-archive: ok"),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{text}");
    assert_eq!(fs::read(&archive).unwrap(), before, "the archive changed");
    assert_eq!(
        fs::read_dir(archive.parent().unwrap()).unwrap().count(),
        1,
        "nothing was written beside the archive"
    );
}

#[test]
fn a_7z_game_plays_from_a_read_only_mount_in_blue() {
    run(0, None);
}

#[test]
fn a_7z_spectrum_tape_plays_from_a_read_only_mount_in_blue() {
    run(1, None);
}

/// A `.tzx` proves no system, inside an archive or not recorded elsewhere.
#[test]
fn a_7z_spectrum_tzx_keeps_its_try_in_blue() {
    run(4, None);
}

/// The existing bulk assignment (Classic view, CLI) is enough: no per-game
/// try is asked for once the person has chosen the system.
#[test]
fn a_game_with_a_chosen_system_needs_no_try() {
    run_with(1, None, true);
}

#[test]
fn a_7z_spectrum_snapshot_plays_from_a_read_only_mount_in_blue() {
    run(2, None);
}

/// Opt-in: `EMUWIZ_REAL_PLAY=<game.7z>` with a private X display.
#[test]
#[ignore = "real RetroArch: needs EMUWIZ_REAL_PLAY and a private DISPLAY"]
fn a_real_game_plays_from_a_mounted_archive() {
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
    let try_once = format!("Try once as {}", case.system);
    let fixture = VerifiedGameFixture::reopen(&root).unwrap();
    let archive = archive_path(case, &root);
    let context = eframe::egui::Context::default();
    context.style_mut(|style| style.animation_time = 0.0);
    let mut app = super::super::tests::fixture(&context);
    app.simple.enabled = true;
    app.library = Arc::new(super::super::verified_game_fixture_tests::load(&fixture));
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
    if std::env::var_os(CHOSEN).is_none() && !case.shows_system() {
        blue.wait_until(|b| b.shown(&try_once), 60);
        assert!(
            !blue.shown(super::super::native_workflows::ARCHIVE_TRY_NOTE),
            "an archive Play can mount is not called unopenable"
        );
        // A folder guess still needs the person, and nothing is mounted to look.
        assert!(!blue.shown(PLAY));
        assert!(play_mounts().is_empty());
        blue.guard_executables(&root);
        blue.click(&try_once);
    }
    blue.wait_until(|b| b.shown("Launch recipe"), 60);
    assert!(!blue.shown(&try_once));
    blue.guard_executables(&root);
    if case.core == "mednafen_saturn" {
        // EmuWiz never picks a Saturn core itself.
        blue.click("Use Sega - Saturn (Beetle Saturn)");
        blue.wait_until(|b| b.shown("! Ready with warnings"), 45);
    }
    assert!(play_mounts().is_empty(), "readiness never mounts");
    blue.click(PLAY);
    if std::env::var_os(REAL).is_some() {
        play_for_real(&mut blue, &root);
    } else {
        let recorded = root.join("retroarch/record/args.txt");
        blue.wait_until(|_| recorded.exists(), 45);
        let args = fs::read_to_string(&recorded).unwrap();
        let handed = args
            .lines()
            .find(|arg| arg.ends_with(case.member))
            .unwrap_or_else(|| panic!("the game inside is handed over: {args}"));
        assert!(handed.contains(archivefs_core::archive_mount_stage::MOUNT_PREFIX));
        assert!(!args.contains(".7z"), "{args}");
    }
    blue.wait_until(|_| play_mounts().is_empty(), 45);
    for _ in 0..5 {
        blue.paint();
    }
    assert!(!blue.saw("could not be launched"), "{:?}", blue.seen);
    println!("journey mounted-archive: ok");
}

/// RetroArch's own network command, on loopback.
pub(super) fn command(text: &str) {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.send_to(text.as_bytes(), "127.0.0.1:55399").unwrap();
}

pub(super) fn files(dir: &Path) -> Vec<(String, u64)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push((
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    path.metadata().unwrap().len(),
                ));
            }
        }
    }
    found
}

/// Plays for a few seconds, saves, quits, and reports what is where.
fn play_for_real(blue: &mut Blue, root: &Path) {
    blue.wait_until(|_| !play_mounts().is_empty(), 45);
    let mounts = play_mounts();
    println!("mounted while playing: {mounts:?}");
    assert!(
        mounts.len() == 1 && mounts[0].contains(" ro,"),
        "{mounts:?}"
    );
    blue.wait_until(|b| b.shown("Stop RetroArch"), 45);
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
        blue.paint();
    }
    command("SCREENSHOT");
    std::thread::sleep(Duration::from_secs(2));
    command("SAVE_STATE");
    std::thread::sleep(Duration::from_secs(3));
    println!("screenshots: {:?}", files(&root.join("shots")));
    if let Some(keep) = std::env::var_os(REAL).map(PathBuf::from) {
        for (name, _) in files(&root.join("shots")) {
            fs::copy(root.join("shots").join(&name), keep.join(&name)).unwrap();
        }
    }
    command("QUIT");
    std::thread::sleep(Duration::from_millis(500));
    command("QUIT");
    blue.wait_until(
        |b| b.saw("RetroArch exited") || play_mounts().is_empty(),
        45,
    );
    for (name, _) in files(&root.join("logs")) {
        let log = fs::read(root.join("logs").join(name)).unwrap();
        for line in String::from_utf8_lossy(&log).lines().filter(|line| {
            let line = line.to_ascii_lowercase();
            [
                "state",
                "sram",
                "save",
                "error",
                "loading content",
                "system dir",
            ]
            .iter()
            .any(|word| line.contains(word))
        }) {
            println!("retroarch: {line}");
        }
    }
    let states = files(&root.join("retroarch/states"));
    println!("save states: {states:?}");
    println!("saves: {:?}", files(&root.join("retroarch/saves")));
    println!("unpacked by RetroArch: {:?}", files(&root.join("unpacked")));
    assert!(
        !states.is_empty(),
        "the save state is in RetroArch's folder"
    );
    assert!(files(&root.join("unpacked")).is_empty());
}
