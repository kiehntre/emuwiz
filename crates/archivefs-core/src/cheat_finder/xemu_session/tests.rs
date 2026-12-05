use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::super::standalone::flatpak::Devices;
use super::super::standalone::{SaveChoice, StandaloneEmulator};
use super::super::xemu_backend::{FRAME_NOTE, RETAIL_RAM};
use super::{
    DISK_LABEL, DiskFormat, DiskTool, NO_FRESH_START, NO_KEEPING, XemuEmulator, XemuFiles,
    XemuFlatpak,
};

struct World {
    home: tempfile::TempDir,
    scratch: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let world = Self {
            home: tempfile::tempdir().unwrap(),
            scratch: tempfile::tempdir().unwrap(),
        };
        for (name, bytes) in [
            ("mcpx.bin", "bootrom"),
            ("bios.bin", "flashrom"),
            ("eeprom.bin", "eeprom"),
            ("xbox_hdd.qcow2", "the player's saves"),
        ] {
            std::fs::write(world.home.path().join(name), bytes).unwrap();
        }
        world
    }

    fn theirs(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn emulator(&self) -> XemuEmulator {
        XemuEmulator::new(
            "/usr/bin/xemu".into(),
            XemuFiles {
                bootrom: self.theirs("mcpx.bin"),
                flashrom: self.theirs("bios.bin"),
                eeprom: self.theirs("eeprom.bin"),
                hard_disk: self.theirs("xbox_hdd.qcow2"),
            },
            RETAIL_RAM,
            0x4343_000C,
        )
    }

    /// With the pretend `qemu-img`.
    fn with_tool(&self) -> XemuEmulator {
        let mut emulator = self.emulator();
        emulator.disk_tool = Some(Box::new(Pretend { broken: false }));
        emulator
    }
}

/// A pretend `qemu-img`. An overlay is a file "overlay of <base>\n" and
/// whatever the game then adds; the disk it holds is the base's bytes and
/// those additions.
struct Pretend {
    /// Its merged images do not hold what the overlay holds.
    broken: bool,
}

fn disk_in(file: &Path) -> String {
    let text = std::fs::read_to_string(file).unwrap();
    match text.strip_prefix("overlay of ") {
        Some(rest) => {
            let (base, added) = rest.split_once('\n').unwrap();
            format!("{}{added}", disk_in(Path::new(base)))
        }
        None => text,
    }
}

impl DiskTool for Pretend {
    fn overlay(&self, base: &Path, _: DiskFormat, overlay: &Path) -> Result<(), String> {
        std::fs::write(overlay, format!("overlay of {}\n", base.display()))
            .map_err(|e| e.to_string())
    }

    fn merge(&self, overlay: &Path, _: DiskFormat, merged: &Path) -> Result<(), String> {
        let mut disk = disk_in(overlay);
        if self.broken {
            disk.push_str(" (damaged)");
        }
        std::fs::write(merged, disk).map_err(|e| e.to_string())
    }

    fn check(&self, _: &Path, _: DiskFormat) -> Result<(), String> {
        Ok(())
    }

    fn same(&self, one: &Path, other: &Path) -> Result<bool, String> {
        Ok(disk_in(one) == disk_in(other))
    }
}

/// As the game saving during the session.
fn game_saves(scratch: &Path, what: &str) {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .append(true)
        .open(scratch.join("xbox-hdd-session.qcow2"))
        .unwrap()
        .write_all(what.as_bytes())
        .unwrap();
}

const GAME: &str = "/games/Robin Hood.iso";

#[test]
fn the_players_hard_disk_is_played_from_but_only_ever_read() {
    let world = World::new();
    let scratch = world.scratch.path();
    let plan = world
        .emulator()
        .prepare(scratch, Path::new(GAME), SaveChoice::PlayersCopies)
        .unwrap();
    // The image is used where it is, under the option that makes every
    // write temporary, with the temporary file in the session's folder.
    assert!(plan.arguments.contains(&OsString::from("-snapshot")));
    assert_eq!(
        plan.environment,
        [(OsString::from("TMPDIR"), OsString::from(scratch))]
    );
    let settings = std::fs::read_to_string(scratch.join("xemu.toml")).unwrap();
    let disk = world.theirs("xbox_hdd.qcow2");
    assert!(
        settings.contains(&format!("hdd_path = '{}'", disk.display())),
        "{settings}"
    );
    assert!(settings.contains("mem_limit = '64'"), "{settings}");
    // The small files are the session's own copies; the originals are as
    // they were.
    for (copy, original, bytes) in [
        ("bootrom.bin", "mcpx.bin", "bootrom"),
        ("flashrom.bin", "bios.bin", "flashrom"),
        ("eeprom.bin", "eeprom.bin", "eeprom"),
    ] {
        assert_eq!(std::fs::read_to_string(scratch.join(copy)).unwrap(), bytes);
        assert_eq!(
            std::fs::read_to_string(world.theirs(original)).unwrap(),
            bytes
        );
        assert!(
            settings.contains(&format!("'{}'", scratch.join(copy).display())),
            "{settings}"
        );
    }
    assert_eq!(std::fs::read_to_string(disk).unwrap(), "the player's saves");
    assert!(!scratch.join("xbox_hdd.qcow2").exists());
}

#[test]
fn without_qemu_img_the_session_says_nothing_can_be_kept() {
    let world = World::new();
    let mut emulator = world.emulator();
    emulator
        .prepare(
            world.scratch.path(),
            Path::new(GAME),
            SaveChoice::PlayersCopies,
        )
        .unwrap();
    assert_eq!(emulator.notes(), [FRAME_NOTE, NO_KEEPING]);
    assert_eq!(emulator.save_choices(), [SaveChoice::PlayersCopies]);
    assert!(emulator.progress(world.scratch.path()).is_empty());
}

#[test]
fn with_qemu_img_the_session_plays_on_an_overlay_and_its_progress_can_be_kept() {
    let world = World::new();
    let scratch = world.scratch.path();
    let mut emulator = world.with_tool();
    let plan = emulator
        .prepare(scratch, Path::new(GAME), SaveChoice::PlayersCopies)
        .unwrap();
    // The overlay is xemu's disk; no temporary-writes option is needed.
    assert!(!plan.arguments.contains(&OsString::from("-snapshot")));
    assert!(plan.environment.is_empty());
    let overlay = scratch.join("xbox-hdd-session.qcow2");
    let settings = std::fs::read_to_string(scratch.join("xemu.toml")).unwrap();
    assert!(
        settings.contains(&format!("hdd_path = '{}'", overlay.display())),
        "{settings}"
    );
    assert_eq!(emulator.notes(), [FRAME_NOTE]);
    // Nothing saved: nothing to keep.
    assert!(emulator.progress(scratch).is_empty());
    game_saves(scratch, " + level 3");
    let kept = emulator.progress(scratch);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].original, world.theirs("xbox_hdd.qcow2"));
    assert_eq!(kept[0].label, DISK_LABEL);
    assert_eq!(
        std::fs::read_to_string(&kept[0].session_file).unwrap(),
        "the player's saves + level 3"
    );
    // Offered, never put in place here.
    assert_eq!(
        std::fs::read_to_string(world.theirs("xbox_hdd.qcow2")).unwrap(),
        "the player's saves"
    );
    assert_eq!(emulator.notes(), [FRAME_NOTE]);
}

#[test]
fn progress_is_not_offered_over_a_hard_disk_that_changed_meanwhile() {
    let world = World::new();
    let scratch = world.scratch.path();
    let mut emulator = world.with_tool();
    emulator
        .prepare(scratch, Path::new(GAME), SaveChoice::PlayersCopies)
        .unwrap();
    game_saves(scratch, " + level 3");
    // Another xemu saved onto the player's disk while the session ran.
    std::fs::write(world.theirs("xbox_hdd.qcow2"), "the player's newer saves").unwrap();
    assert!(emulator.progress(scratch).is_empty());
    assert!(
        emulator
            .notes()
            .iter()
            .any(|note| note.contains("changed by something else")),
        "{:?}",
        emulator.notes()
    );
    assert_eq!(
        std::fs::read_to_string(world.theirs("xbox_hdd.qcow2")).unwrap(),
        "the player's newer saves"
    );
}

#[test]
fn a_merged_disk_that_does_not_match_the_session_is_not_offered() {
    let world = World::new();
    let scratch = world.scratch.path();
    let mut emulator = world.emulator();
    emulator.disk_tool = Some(Box::new(Pretend { broken: true }));
    emulator
        .prepare(scratch, Path::new(GAME), SaveChoice::PlayersCopies)
        .unwrap();
    game_saves(scratch, " + level 3");
    assert!(emulator.progress(scratch).is_empty());
    assert!(
        emulator
            .notes()
            .iter()
            .any(|note| note.contains("does not match")),
        "{:?}",
        emulator.notes()
    );
}

#[test]
fn a_fresh_game_runs_over_the_blank_disk_and_reads_nothing_of_the_players() {
    let world = World::new();
    let scratch = world.scratch.path();
    let blank = world.theirs("blank.qcow2");
    std::fs::write(&blank, "blank formatted disk").unwrap();
    let mut emulator = world.with_tool();
    emulator.blank_hard_disk = Some(blank.clone());
    assert_eq!(
        emulator.save_choices(),
        [SaveChoice::PlayersCopies, SaveChoice::Fresh]
    );
    // The player's own disk is not even looked at.
    emulator.files.hard_disk = world.theirs("not-read.qcow2");
    emulator
        .prepare(scratch, Path::new(GAME), SaveChoice::Fresh)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(scratch.join("xbox-hdd-session.qcow2")).unwrap(),
        format!("overlay of {}\n", blank.display())
    );
    game_saves(scratch, " + a new game");
    // A fresh game has no disk of the player's to replace.
    assert!(emulator.progress(scratch).is_empty());
    assert_eq!(
        std::fs::read_to_string(&blank).unwrap(),
        "blank formatted disk"
    );
}

#[test]
fn xemu_is_given_the_game_its_own_settings_and_a_monitor_inside_the_folder() {
    let world = World::new();
    let scratch = world.scratch.path();
    let plan = world
        .emulator()
        .prepare(scratch, Path::new(GAME), SaveChoice::PlayersCopies)
        .unwrap();
    assert_eq!(plan.program, Path::new("/usr/bin/xemu"));
    let monitor = scratch.join("qmp.sock");
    let debugger = scratch.join("gdb.sock");
    assert_eq!(plan.sockets, [monitor.clone(), debugger.clone()]);
    let expected: Vec<OsString> = vec![
        "-config_path".into(),
        scratch.join("xemu.toml").into(),
        "-dvd_path".into(),
        GAME.into(),
        "-snapshot".into(),
        "-qmp".into(),
        format!("unix:{},server=on,wait=off", monitor.display()).into(),
        "-gdb".into(),
        format!("unix:{},server=on,wait=off", debugger.display()).into(),
    ];
    assert_eq!(plan.arguments, expected);
    assert_eq!(plan.preflight, None);
}

#[test]
fn without_the_blank_disk_a_fresh_start_is_refused_in_plain_words_and_nothing_is_read() {
    let world = World::new();
    let refused = world
        .emulator()
        .prepare(world.scratch.path(), Path::new(GAME), SaveChoice::Fresh)
        .unwrap_err();
    assert_eq!(refused, NO_FRESH_START);
    assert_eq!(std::fs::read_dir(world.scratch.path()).unwrap().count(), 0);
}

#[test]
fn a_missing_hard_disk_or_a_name_the_settings_cannot_hold_refuses() {
    let world = World::new();
    let mut emulator = world.emulator();
    emulator.files.hard_disk = world.theirs("gone.qcow2");
    assert!(
        emulator
            .prepare(
                world.scratch.path(),
                Path::new(GAME),
                SaveChoice::PlayersCopies
            )
            .is_err()
    );
    assert_eq!(std::fs::read_dir(world.scratch.path()).unwrap().count(), 0);

    let world = World::new();
    let odd = world.theirs("it's.bin");
    std::fs::write(&odd, "saves").unwrap();
    let mut emulator = world.emulator();
    emulator.files.hard_disk = odd;
    let refused = emulator
        .prepare(
            world.scratch.path(),
            Path::new(GAME),
            SaveChoice::PlayersCopies,
        )
        .unwrap_err();
    assert!(refused.contains("cannot hold"), "{refused}");
    assert!(!world.scratch.path().join("xemu.toml").exists());
}

#[test]
fn settings_already_in_the_folder_are_never_replaced() {
    let world = World::new();
    std::fs::write(world.scratch.path().join("xemu.toml"), "theirs").unwrap();
    assert!(
        world
            .emulator()
            .prepare(
                world.scratch.path(),
                Path::new(GAME),
                SaveChoice::PlayersCopies
            )
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(world.scratch.path().join("xemu.toml")).unwrap(),
        "theirs"
    );
}

#[test]
fn a_comma_in_the_folder_s_name_does_not_cut_the_monitor_option_short() {
    assert_eq!(
        super::option_value(Path::new("/tmp/a,b/xemu-monitor.sock")).unwrap(),
        "/tmp/a,,b/xemu-monitor.sock"
    );
}

fn flatpak(world: &World) -> XemuFlatpak {
    XemuFlatpak {
        flatpak: "/usr/bin/flatpak".into(),
        user_dir: world.theirs("flatpak-installation"),
        commit: "2f8b8889edcf69fb2ba2a8691371a7bb49febeba360e9c87555379c50ba946e9".into(),
        devices: Devices::GraphicsOnly,
        protect: vec![world.theirs(".var/app/app.xemu.xemu")],
        extra_options: Vec::new(),
    }
}

#[test]
fn a_flatpak_xemu_is_given_only_the_session_folder_and_read_only_game_and_disk() {
    let world = World::new();
    let scratch = world.scratch.path();
    let mut emulator = world.with_tool();
    emulator.flatpak = Some(flatpak(&world));
    let plan = emulator
        .prepare(scratch, Path::new(GAME), SaveChoice::PlayersCopies)
        .unwrap();
    assert_eq!(plan.program, Path::new("/usr/bin/flatpak"));
    let disk = world.theirs("xbox_hdd.qcow2");
    for wanted in [
        "--nofilesystem=host:reset".to_string(),
        "--nofilesystem=home".to_string(),
        "--nodevice=all".to_string(),
        "--device=dri".to_string(),
        format!("--filesystem={}", scratch.display()),
        format!("--filesystem={GAME}:ro"),
        format!("--filesystem={}:ro", disk.display()),
        "--commit=2f8b8889edcf69fb2ba2a8691371a7bb49febeba360e9c87555379c50ba946e9".to_string(),
    ] {
        assert!(
            plan.arguments.contains(&OsString::from(&wanted)),
            "{wanted} in {:?}",
            plan.arguments
        );
    }
    // xemu's own arguments follow the application id.
    let app = plan
        .arguments
        .iter()
        .position(|a| a == "app.xemu.xemu")
        .unwrap();
    assert_eq!(plan.arguments[app + 1], "-config_path");
    assert!(plan.environment.contains(&(
        OsString::from("FLATPAK_USER_DIR"),
        world.theirs("flatpak-installation").into()
    )));
    // The session proves the sandbox before xemu starts: the player's xemu
    // folder and hard disk must be out of reach.
    let proof = plan.preflight.expect("a Flatpak launch is proven first");
    let script = proof
        .arguments
        .last()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        script.contains(&format!("'{}'", disk.display())),
        "{script}"
    );
    assert!(
        script.contains(&format!(
            "'{}'",
            world.theirs(".var/app/app.xemu.xemu").display()
        )),
        "{script}"
    );
    assert!(script.contains("/dev/input"), "{script}");
    assert!(scratch.join("home").is_dir());
}

#[test]
fn a_flatpak_xemu_without_qemu_img_keeps_its_temporary_disk_file_in_the_session_folder() {
    let world = World::new();
    let scratch = world.scratch.path();
    let mut emulator = world.emulator();
    emulator.flatpak = Some(flatpak(&world));
    let plan = emulator
        .prepare(scratch, Path::new(GAME), SaveChoice::PlayersCopies)
        .unwrap();
    let inside = format!("--env=TMPDIR={}", scratch.display());
    assert!(
        plan.arguments.contains(&OsString::from(&inside)),
        "{:?}",
        plan.arguments
    );
    assert!(plan.arguments.contains(&OsString::from("-snapshot")));
}

#[test]
fn a_silent_session_gives_xemu_a_silent_sound_output_and_others_do_not() {
    let silent = |on: bool| {
        let world = World::new();
        let mut emulator = world.emulator();
        emulator.silent = on;
        let plan = emulator
            .prepare(
                world.scratch.path(),
                Path::new(GAME),
                SaveChoice::PlayersCopies,
            )
            .unwrap();
        plan.environment
            .iter()
            .any(|(name, value)| name == "SDL_AUDIODRIVER" && value == "dummy")
    };
    assert!(silent(true));
    assert!(!silent(false));
}

#[test]
fn on_a_test_display_controller_one_is_the_keyboard() {
    let world = World::new();
    let mut emulator = world.emulator();
    emulator.keyboard = true;
    emulator
        .prepare(
            world.scratch.path(),
            Path::new(GAME),
            SaveChoice::PlayersCopies,
        )
        .unwrap();
    let settings = std::fs::read_to_string(world.scratch.path().join("xemu.toml")).unwrap();
    assert!(
        settings.ends_with("[input.bindings]\nport1 = 'keyboard'\n"),
        "{settings}"
    );
    let world = World::new();
    world
        .emulator()
        .prepare(
            world.scratch.path(),
            Path::new(GAME),
            SaveChoice::PlayersCopies,
        )
        .unwrap();
    let settings = std::fs::read_to_string(world.scratch.path().join("xemu.toml")).unwrap();
    assert!(!settings.contains("input.bindings"), "{settings}");
}

/// xemu closes at once, saying only that the path is too long, when a
/// control socket's path does not fit: the session refuses first, in plain
/// words.
#[test]
fn a_session_folder_too_deep_for_the_control_sockets_is_refused_in_plain_words() {
    let world = World::new();
    let deep = world.scratch.path().join("d".repeat(120));
    std::fs::create_dir(&deep).unwrap();
    let refused = world
        .emulator()
        .prepare(&deep, Path::new(GAME), SaveChoice::PlayersCopies)
        .unwrap_err();
    assert!(
        refused.contains("too long for xemu's control sockets"),
        "{refused}"
    );
    assert!(refused.contains("at most 107"), "{refused}");
}
