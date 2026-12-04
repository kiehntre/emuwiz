use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::super::standalone::{SaveChoice, StandaloneEmulator};
use super::super::xemu_backend::RETAIL_RAM;
use super::{NO_FRESH_START, XemuEmulator, XemuFiles};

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
        XemuEmulator {
            executable: "/usr/bin/xemu".into(),
            files: XemuFiles {
                bootrom: self.theirs("mcpx.bin"),
                flashrom: self.theirs("bios.bin"),
                eeprom: self.theirs("eeprom.bin"),
                hard_disk: self.theirs("xbox_hdd.qcow2"),
            },
            ram: RETAIL_RAM,
            expected_title_id: 0x4343_000C,
        }
    }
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
fn xemu_is_given_the_game_its_own_settings_and_a_monitor_inside_the_folder() {
    let world = World::new();
    let scratch = world.scratch.path();
    let plan = world
        .emulator()
        .prepare(scratch, Path::new(GAME), SaveChoice::PlayersCopies)
        .unwrap();
    assert_eq!(plan.program, Path::new("/usr/bin/xemu"));
    let monitor = scratch.join("xemu-monitor.sock");
    assert_eq!(plan.sockets, [monitor.clone()]);
    let expected: Vec<OsString> = vec![
        "-config_path".into(),
        scratch.join("xemu.toml").into(),
        "-dvd_path".into(),
        GAME.into(),
        "-snapshot".into(),
        "-qmp".into(),
        format!("unix:{},server=on,wait=off", monitor.display()).into(),
    ];
    assert_eq!(plan.arguments, expected);
}

#[test]
fn a_fresh_start_is_refused_in_plain_words_and_nothing_is_read() {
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
    let odd = world.theirs("it's.qcow2");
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
