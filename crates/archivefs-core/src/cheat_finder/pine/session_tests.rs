use super::*;

const DEPLOYMENT: &str = "f8162e3d6b0ce75f54d0e10605d368b3678fda969bb1e806277500156c85fa10";

struct Fixture {
    _temp: tempfile::TempDir,
    scratch: PathBuf,
    players: PathBuf,
    game: PathBuf,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (scratch, players) = (root.join("scratch"), root.join("players"));
    for folder in [&scratch, &players, &players.join("sstates")] {
        std::fs::create_dir(folder).unwrap();
    }
    std::fs::write(players.join("bios.bin"), b"bios").unwrap();
    std::fs::write(players.join("Mcd001.ps2"), b"card one").unwrap();
    std::fs::write(
        players.join("sstates/SCUS-97472 (C19A374E).01.p2s"),
        b"state",
    )
    .unwrap();
    std::fs::write(players.join("sstates/SCUS-97472 (C19A374E).255.p2s"), b"x").unwrap();
    std::fs::write(
        players.join("sstates/SLUS-00000 (00000000).01.p2s"),
        b"other",
    )
    .unwrap();
    let game = root.join("game.iso");
    std::fs::write(&game, b"iso").unwrap();
    Fixture {
        _temp: temp,
        scratch,
        players,
        game,
    }
}

fn emulator(f: &Fixture) -> Pcsx2 {
    let mut pcsx2 = Pcsx2::new(
        "/usr/bin/flatpak".into(),
        "/home/player/.local/share/flatpak".into(),
        DEPLOYMENT.into(),
        f.players.join("bios.bin"),
        Expected {
            serial: "SCUS-97472".into(),
            crc: "c19a374e".into(),
        },
    );
    pcsx2.cards.push(Card {
        slot: 1,
        file: f.players.join("Mcd001.ps2"),
    });
    pcsx2.states = Some(f.players.join("sstates"));
    pcsx2
}

fn has(plan: &LaunchPlan, argument: &str) -> bool {
    plan.arguments.iter().any(|a| a.to_str() == Some(argument))
}

#[test]
fn the_players_copies_are_brought_in_and_the_originals_are_named_for_keeping() {
    let f = fixture();
    let mut pcsx2 = emulator(&f);
    let plan = pcsx2
        .prepare(&f.scratch, &f.game, SaveChoice::PlayersCopies)
        .unwrap();

    let card = Pcsx2::cards_folder(&f.scratch).join("Mcd001.ps2");
    assert_eq!(std::fs::read(&card).unwrap(), b"card one");
    let states = Pcsx2::states_folder(&f.scratch);
    assert_eq!(
        std::fs::read(states.join("SCUS-97472 (C19A374E).01.p2s")).unwrap(),
        b"state"
    );
    // Only this game's states in PCSX2's own slots: not the capture slot,
    // not another game's.
    assert_eq!(std::fs::read_dir(&states).unwrap().count(), 1);

    let ini = std::fs::read_to_string(f.scratch.join("pcsx2/PCSX2/inis/PCSX2.ini")).unwrap();
    assert!(ini.contains("EnablePINE = true"));
    assert!(ini.contains("Slot1_Filename = Mcd001.ps2"));
    assert!(ini.contains("Slot2_Enable = false"));
    assert!(ini.contains("BIOS = bios.bin"));

    assert_eq!(
        pcsx2.progress(&f.scratch),
        vec![Progress {
            session_file: card,
            original: f.players.join("Mcd001.ps2"),
            label: "Memory card 1".into(),
            left_by_itself: false,
        }]
    );
    assert_eq!(plan.sockets, vec![f.scratch.join("run/pcsx2.sock")]);
    // The player's files are as they were.
    assert_eq!(
        std::fs::read(f.players.join("Mcd001.ps2")).unwrap(),
        b"card one"
    );
}

#[test]
fn a_fresh_game_reads_none_of_the_players_saves() {
    let f = fixture();
    let mut pcsx2 = emulator(&f);
    pcsx2
        .prepare(&f.scratch, &f.game, SaveChoice::Fresh)
        .unwrap();
    assert_eq!(
        std::fs::read_dir(Pcsx2::cards_folder(&f.scratch))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        std::fs::read_dir(Pcsx2::states_folder(&f.scratch))
            .unwrap()
            .count(),
        0
    );
    assert!(pcsx2.progress(&f.scratch).is_empty());
    let ini = std::fs::read_to_string(f.scratch.join("pcsx2/PCSX2/inis/PCSX2.ini")).unwrap();
    assert!(ini.contains("Slot1_Filename = CheatFinderSession.ps2"));
}

#[test]
fn the_launch_cannot_reach_the_players_own_pcsx2() {
    let f = fixture();
    let mut pcsx2 = emulator(&f);
    pcsx2.hide_devices = true;
    let plan = pcsx2
        .prepare(&f.scratch, &f.game, SaveChoice::Fresh)
        .unwrap();
    assert_eq!(plan.program, PathBuf::from("/usr/bin/flatpak"));
    assert!(has(&plan, "--nofilesystem=host:reset"));
    assert!(has(&plan, &format!("--commit={DEPLOYMENT}")));
    assert!(has(&plan, "--unshare=network"));
    assert!(has(&plan, "--nodevice=all"));
    assert!(has(&plan, &format!("--filesystem={}", f.scratch.display())));
    assert!(has(&plan, &format!("--filesystem={}:ro", f.game.display())));
    // Exactly two filesystem grants: the session folder and the game.
    let grants = plan
        .arguments
        .iter()
        .filter(|a| a.to_string_lossy().starts_with("--filesystem="))
        .count();
    assert_eq!(grants, 2);
    assert_eq!(
        plan.environment,
        vec![(
            OsString::from("FLATPAK_USER_DIR"),
            OsString::from("/home/player/.local/share/flatpak")
        )]
    );
    // The proof step runs in the same sandbox and names what must be out
    // of reach: the player's card, states and BIOS.
    let proof = plan.preflight.as_ref().unwrap();
    let script = proof
        .arguments
        .last()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    for path in ["Mcd001.ps2", "sstates", "bios.bin"] {
        assert!(script.contains(&f.players.join(path).display().to_string()));
    }
    assert!(script.contains("/dev/input"));
    // Options end before the application; the game is the last argument.
    assert_eq!(plan.arguments.last().unwrap(), f.game.as_os_str());
}

#[test]
fn a_game_without_a_verified_identity_or_a_tested_pcsx2_is_refused() {
    let f = fixture();
    let mut pcsx2 = emulator(&f);
    pcsx2.expected.serial = "../x".into();
    assert!(
        pcsx2
            .prepare(&f.scratch, &f.game, SaveChoice::Fresh)
            .is_err()
    );
    let mut pcsx2 = emulator(&f);
    pcsx2.deployment = "latest".into();
    assert!(
        pcsx2
            .prepare(&f.scratch, &f.game, SaveChoice::Fresh)
            .is_err()
    );
    let mut pcsx2 = emulator(&f);
    pcsx2.cards.push(Card {
        slot: 1,
        file: f.players.join("Mcd001.ps2"),
    });
    assert!(
        pcsx2
            .prepare(&f.scratch, &f.game, SaveChoice::PlayersCopies)
            .is_err()
    );
}

#[test]
fn another_game_is_not_connected() {
    let expected = Expected {
        serial: "SCUS-97472".into(),
        crc: "C19A374E".into(),
    };
    let game = |serial: &str, crc: &str| Game {
        emulator: "PCSX2 v2.8.2".into(),
        title: "t".into(),
        serial: serial.into(),
        crc: crc.into(),
        version: "1.00".into(),
    };
    assert!(same_game(&game("SCUS-97472", "c19a374e"), &expected).is_ok());
    assert!(same_game(&game("SCUS-97472", "00000000"), &expected).is_err());
    assert!(same_game(&game("SLUS-20000", "C19A374E"), &expected).is_err());
}

#[test]
fn the_expected_game_comes_from_the_verified_disc_key() {
    assert_eq!(
        Expected::from_disc_key("disc:ps2|SCUS-97472|crc=C19A374E"),
        Some(Expected {
            serial: "SCUS-97472".into(),
            crc: "C19A374E".into(),
        })
    );
    for not in [
        "disc:ps1|SCUS-97472|crc=C19A374E",
        "disc:ps2|SCUS-97472",
        "disc:ps2|../x|crc=C19A374E",
        "disc:ps2|SCUS-97472|crc=xyz",
    ] {
        assert_eq!(Expected::from_disc_key(not), None, "{not}");
    }
}

#[test]
fn extra_settings_are_added_but_never_the_sessions_own_sections() {
    let f = fixture();
    let mut pcsx2 = emulator(&f);
    pcsx2.settings_extra = "[Pad1]\nType = DualShock2\nCross = Keyboard/X\n".into();
    pcsx2
        .prepare(&f.scratch, &f.game, SaveChoice::Fresh)
        .unwrap();
    let ini = std::fs::read_to_string(f.scratch.join("pcsx2/PCSX2/inis/PCSX2.ini")).unwrap();
    assert!(ini.ends_with("[Pad1]\nType = DualShock2\nCross = Keyboard/X\n"));

    let f = fixture();
    let mut pcsx2 = emulator(&f);
    pcsx2.settings_extra = "[emucore]\nEnablePINE = false\n".into();
    assert!(
        pcsx2
            .prepare(&f.scratch, &f.game, SaveChoice::Fresh)
            .is_err()
    );
}
