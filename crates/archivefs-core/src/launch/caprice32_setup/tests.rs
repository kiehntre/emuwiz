use super::*;
use crate::launch::safe_launch_sandbox::CleanupOutcome;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::time::Duration;

const KEY: &str = "tosec-cpc:fixture-game";

fn write_program(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn dsk_bytes() -> Vec<u8> {
    let mut bytes = vec![0x11; 4096];
    bytes[..34].copy_from_slice(b"EXTENDED CPC DSK File\r\nDisk-Info\r\n");
    bytes
}

/// A scratch install (`cap32` with `rom/` beside it), a scratch EmuWiz
/// setup and seed folder, and one disposable DSK. Nothing outside the
/// temporary directory is read or written.
struct Fixture {
    dir: tempfile::TempDir,
    paths: Caprice32Paths,
    program: PathBuf,
    game: PathBuf,
}

impl Fixture {
    fn new(body: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let install = root.join("install");
        std::fs::create_dir_all(install.join("rom")).unwrap();
        let program = install.join("cap32");
        write_program(&program, body);
        for name in ["cpc464.rom", "cpc6128.rom", "amsdos.rom"] {
            std::fs::write(install.join("rom").join(name), vec![0x42; 16384]).unwrap();
        }
        let game = root.join("Game (Side A).dsk");
        std::fs::write(&game, dsk_bytes()).unwrap();
        let paths = Caprice32Paths {
            setup_file: root.join("config/caprice32_setup.json"),
            seed_directory: root.join("data/caprice32"),
        };
        Self {
            dir,
            paths,
            program,
            game,
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// A complete setup: program, CPC 6128, accepted ROMs, acknowledged.
    fn complete(body: &str) -> Self {
        let f = Self::new(body);
        let mut setup = Caprice32Setup {
            executable: Some(f.program.clone()),
            machine: Some(Caprice32Machine::Cpc6128),
            disposable_session_acknowledged: true,
            ..Default::default()
        };
        setup.accepted_roms = resolve_setup(&setup, None).current_roms;
        assert_eq!(setup.accepted_roms.len(), 2);
        save_setup(&f.paths.setup_file, &setup).unwrap();
        assert!(f.resolution().eligible(), "{:?}", f.resolution().blockers);
        f
    }

    fn setup(&self) -> Caprice32Setup {
        load_setup(&self.paths.setup_file).unwrap()
    }

    fn resolution(&self) -> Caprice32Resolution {
        resolve_setup(&self.setup(), None)
    }

    fn offered(&self) -> CapturedFileIdentity {
        CapturedFileIdentity::capture(&std::fs::symlink_metadata(&self.game).unwrap())
    }

    fn launch_with(
        &self,
        identify: impl FnOnce(&Path, &[u8; 32], u64) -> Result<VerifiedCpcIdentity, String>,
    ) -> Result<LaunchedCaprice32, Caprice32LaunchRefusal> {
        let resolution = self.resolution();
        self.launch_as(
            &resolution.profile_id().unwrap_or_default(),
            &resolution.executable_identity.unwrap(),
            identify,
        )
    }

    fn launch_as(
        &self,
        profile_id: &str,
        executable: &CapturedFileIdentity,
        identify: impl FnOnce(&Path, &[u8; 32], u64) -> Result<VerifiedCpcIdentity, String>,
    ) -> Result<LaunchedCaprice32, Caprice32LaunchRefusal> {
        self.launch_keyed(profile_id, executable, KEY, identify)
    }

    fn launch_keyed(
        &self,
        profile_id: &str,
        executable: &CapturedFileIdentity,
        key: &str,
        identify: impl FnOnce(&Path, &[u8; 32], u64) -> Result<VerifiedCpcIdentity, String>,
    ) -> Result<LaunchedCaprice32, Caprice32LaunchRefusal> {
        let base = self.root().join("run");
        std::fs::create_dir_all(&base).unwrap();
        launch_selected_cpc(
            &self.paths,
            None,
            profile_id,
            executable,
            &self.game,
            key,
            &self.offered(),
            identify,
            || SandboxManager::open(&base),
        )
    }

    fn launch(&self) -> Result<LaunchedCaprice32, Caprice32LaunchRefusal> {
        self.launch_with(catalogue)
    }
}

/// Test-only stand-in for the catalogue: it "matches" exactly the bytes it
/// is given. Production identity comes only from a whole-file DAT match.
fn catalogue(_: &Path, sha256: &[u8; 32], _: u64) -> Result<VerifiedCpcIdentity, String> {
    matched(KEY, sha256)
}

/// A catalogue answer naming `key` and listing the whole-file SHA-256 `sha`.
fn matched(key: &str, sha: &[u8; 32]) -> Result<VerifiedCpcIdentity, String> {
    let hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
    VerifiedCpcIdentity::from_catalogue_match(key.into(), "SHA-256".into(), hex)
}

fn wait(launched: &mut LaunchedCaprice32) -> Option<i32> {
    for _ in 0..2000 {
        if let Some(report) = launched.process.process.poll() {
            return report.status.as_ref().ok().and_then(|status| status.code());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("stand-in emulator did not exit")
}

fn wait_cleanup(launched: &LaunchedCaprice32) -> CleanupOutcome {
    for _ in 0..2000 {
        let outcome = launched.process.cleanup_outcome();
        if outcome != CleanupOutcome::Running {
            return outcome;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("workspace cleanup never finished")
}

#[test]
fn an_empty_setup_offers_nothing_and_never_defaults_a_choice() {
    let setup = Caprice32Setup::default();
    let resolution = resolve_setup(&setup, None);
    assert!(resolution.standalone_input().is_none());
    assert_eq!(
        resolution.blockers,
        vec![
            Caprice32SetupBlocker::EmulatorMissing,
            Caprice32SetupBlocker::MachineNotChosen,
            Caprice32SetupBlocker::DisposableSessionNotAcknowledged,
        ]
    );
    assert_eq!(resolution.firmware, FirmwareReadiness::Unknown);
}

#[test]
fn a_complete_setup_is_eligible_with_present_unverified_firmware() {
    let f = Fixture::complete("exit 0");
    let resolution = f.resolution();
    let input = resolution.standalone_input().unwrap();
    assert!(input.eligible);
    assert_eq!(input.adapter_id, ADAPTER_ID);
    assert_eq!(input.firmware, FirmwareReadiness::PresentUnverified);
    assert!(input.profile_id.starts_with("caprice32:"));
    assert!(input.profile_id.len() < 64);
    assert_eq!(
        resolution.roms.iter().map(|r| r.name).collect::<Vec<_>>(),
        ["cpc6128.rom", "amsdos.rom"]
    );
    assert!(resolution.roms.iter().all(|r| r.present));
}

#[test]
fn a_path_symlink_is_reported_with_its_target_and_used_only_once_selected() {
    let f = Fixture::new("exit 0");
    let bin = f.root().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    symlink(&f.program, bin.join("caprice32")).unwrap();
    let path_env = std::ffi::OsString::from(bin.as_os_str());
    let setup = Caprice32Setup::default();
    let resolution = resolve_setup(&setup, Some(&path_env));
    assert!(resolution.executable.is_none());
    assert_eq!(
        resolution.blockers[0],
        Caprice32SetupBlocker::EmulatorOnlyThroughLink {
            link: bin.join("caprice32"),
            target: Some(f.program.clone()),
        }
    );
    // The panel stays reachable: a blocked candidate exists.
    let input = resolution.standalone_input().unwrap();
    assert!(!input.eligible);
    assert_eq!(input.profile_id, UNSELECTED_PROFILE_ID);
    // Selecting the canonical target explicitly resolves it.
    let chosen = Caprice32Setup {
        executable: Some(f.program.clone()),
        ..Default::default()
    };
    let resolution = resolve_setup(&chosen, Some(&path_env));
    assert_eq!(resolution.executable.as_deref(), Some(f.program.as_path()));
    // A selected path that itself passes through a link is refused.
    let through_link = Caprice32Setup {
        executable: Some(bin.join("caprice32")),
        ..Default::default()
    };
    assert_eq!(
        resolve_setup(&through_link, None).blockers[0],
        Caprice32SetupBlocker::EmulatorUnsafe(bin.join("caprice32"))
    );
}

#[test]
fn several_programs_on_path_must_be_chosen_between() {
    let f = Fixture::new("exit 0");
    let one = f.root().join("one");
    let two = f.root().join("two");
    for dir in [&one, &two] {
        std::fs::create_dir_all(dir).unwrap();
    }
    write_program(&one.join("caprice32"), "exit 0");
    write_program(&two.join("cap32"), "exit 0");
    let path_env = std::env::join_paths([&one, &two]).unwrap();
    let resolution = resolve_setup(&Caprice32Setup::default(), Some(&path_env));
    assert!(resolution.executable.is_none());
    assert!(matches!(
        &resolution.blockers[0],
        Caprice32SetupBlocker::EmulatorAmbiguous(found) if found.len() == 2
    ));
}

/// Owner instruction 15 (#753): a CPC 464 choice has no disc ROM, so the
/// setup names the models that can run disk games with the ROM files that
/// are already there. Nothing is added or downloaded.
#[test]
fn a_cpc_464_choice_is_offered_the_models_whose_disc_rom_files_are_present() {
    let f = Fixture::complete("exit 0");
    assert!(!Caprice32Machine::Cpc464.has_disc_rom());
    assert!(Caprice32Machine::Cpc664.has_disc_rom());
    assert!(Caprice32Machine::Cpc6128.has_disc_rom());
    let mut setup = f.setup();
    setup.machine = Some(Caprice32Machine::Cpc464);
    // This install has cpc464.rom, cpc6128.rom and amsdos.rom.
    assert_eq!(
        resolve_setup(&setup, None).disc_ready_machines,
        vec![Caprice32Machine::Cpc6128]
    );
    let rom = f.program.parent().unwrap().join("rom");
    std::fs::write(rom.join("cpc664.rom"), vec![0x42; 16384]).unwrap();
    assert_eq!(
        resolve_setup(&setup, None).disc_ready_machines,
        vec![Caprice32Machine::Cpc6128, Caprice32Machine::Cpc664]
    );
    // Without the disc ROM file no model can run disk games: none offered.
    std::fs::remove_file(rom.join("amsdos.rom")).unwrap();
    assert!(resolve_setup(&setup, None).disc_ready_machines.is_empty());
    // No program known: no rom folder to look in.
    assert!(
        resolve_setup(&Caprice32Setup::default(), Some(std::ffi::OsStr::new("")))
            .disc_ready_machines
            .is_empty()
    );
}

#[test]
fn a_missing_rom_is_a_named_blocker_and_firmware_is_missing() {
    let f = Fixture::complete("exit 0");
    let mut setup = f.setup();
    // The CPC 664 needs cpc664.rom, which this install does not have.
    setup.machine = Some(Caprice32Machine::Cpc664);
    let resolution = resolve_setup(&setup, None);
    assert_eq!(resolution.firmware, FirmwareReadiness::Missing);
    assert!(
        resolution
            .blockers
            .contains(&Caprice32SetupBlocker::FirmwareMissing {
                folder: f.program.parent().unwrap().join("rom"),
                missing: vec!["cpc664.rom"],
            })
    );
    let text = resolution.first_blocker().unwrap();
    assert!(text.contains("cpc664.rom"), "{text}");
    let input = resolution.standalone_input().unwrap();
    assert!(!input.eligible);
    assert_eq!(input.firmware, FirmwareReadiness::Missing);
    // A ROM that is a symbolic link is refused like a missing one.
    let rom = f.program.parent().unwrap().join("rom/amsdos.rom");
    std::fs::remove_file(&rom).unwrap();
    symlink(f.root().join("Game (Side A).dsk"), &rom).unwrap();
    let resolution = f.resolution();
    assert_eq!(resolution.firmware, FirmwareReadiness::Missing);
    assert!(matches!(
        resolution.blockers[0],
        Caprice32SetupBlocker::FirmwareMissing { .. }
    ));
}

#[test]
fn rom_consent_is_explicit_and_bound_to_the_accepted_bytes() {
    let f = Fixture::complete("exit 0");
    let mut setup = f.setup();
    setup.accepted_roms.clear();
    assert_eq!(
        resolve_setup(&setup, None).blockers,
        vec![Caprice32SetupBlocker::UnverifiedFirmwareNotAccepted]
    );
    // A replaced ROM (same name, same size) voids the consent.
    std::fs::write(
        f.program.parent().unwrap().join("rom/cpc6128.rom"),
        vec![0x43; 16384],
    )
    .unwrap();
    assert_eq!(
        f.resolution().blockers,
        vec![Caprice32SetupBlocker::FirmwareChangedSinceAccepted]
    );
    assert!(matches!(
        f.launch(),
        Err(Caprice32LaunchRefusal::Setup(text)) if text.contains("not the files you accepted")
    ));
}

#[test]
fn the_seed_is_exact_repaired_when_edited_and_never_made_through_a_link() {
    let f = Fixture::new("exit 0");
    let seed = ensure_isolated_seed(
        &f.paths.seed_directory,
        Caprice32Machine::Cpc464,
        &f.program,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&seed).unwrap(),
        isolated_config_seed(
            Caprice32Machine::Cpc464,
            &f.program.parent().unwrap().join("rom")
        )
    );
    std::fs::write(&seed, "[system]\nmodel=2\n").unwrap();
    ensure_isolated_seed(
        &f.paths.seed_directory,
        Caprice32Machine::Cpc464,
        &f.program,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&seed).unwrap(),
        isolated_config_seed(
            Caprice32Machine::Cpc464,
            &f.program.parent().unwrap().join("rom")
        )
    );
    let elsewhere = f.root().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let link = f.root().join("linked");
    symlink(&elsewhere, &link).unwrap();
    assert!(
        ensure_isolated_seed(
            &link.join("caprice32"),
            Caprice32Machine::Cpc6128,
            &f.program
        )
        .is_err()
    );
    assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
}

#[test]
fn a_verified_dsk_launches_in_scratch_and_the_original_never_changes() {
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join("argv");
    // The stand-in records its argv and working directory, then tries to
    // write next to the disk it was given (the scratch copy).
    let f = Fixture::complete(&format!(
        "printf '%s\\n' \"$PWD\" \"$@\" > '{}'\nfor last; do :; done\necho changed >> \"$last\"\nexit 0",
        marker.display()
    ));
    let before = std::fs::read(&f.game).unwrap();
    let mut launched = f.launch().unwrap();
    assert_eq!(launched.machine, Caprice32Machine::Cpc6128);
    assert_eq!(launched.format, Caprice32MediaFormat::Dsk);
    assert_eq!(wait(&mut launched), Some(0));
    assert_eq!(wait_cleanup(&launched), CleanupOutcome::Removed);
    assert!(!launched.workspace.exists());
    assert_eq!(
        std::fs::read(&f.game).unwrap(),
        before,
        "original untouched"
    );
    let argv = std::fs::read_to_string(&marker).unwrap();
    let lines: Vec<_> = argv.lines().collect();
    assert_eq!(lines[0], launched.workspace.display().to_string());
    assert_eq!(lines[1], "--cfg_file");
    assert!(lines[2].starts_with(&launched.workspace.display().to_string()));
    // The disk handed over (last) is the game's kept disk (owner instruction
    // 10, 2026-12-05): in EmuWiz's kept copies under the manager's own base,
    // under a name EmuWiz made, and never the library file. It is not in the
    // workspace, so what the game saves is still there after cleanup.
    let disk = Path::new(*lines.last().unwrap());
    let kept_copies = f.root().join("run/emuwiz/game-working");
    assert!(disk.starts_with(&kept_copies), "{}", disk.display());
    assert!(!disk.starts_with(&launched.workspace));
    assert_ne!(disk, f.game);
    assert_eq!(disk.file_name().unwrap(), "disk.dsk");
    // Caprice32's own F1 Save opens in the kept disk's folder (Option A,
    // owner instruction 12): nothing else comes between config and disk.
    assert_eq!(lines.len(), 6, "{lines:?}");
    assert_eq!(lines[3], "-O");
    assert_eq!(
        lines[4],
        format!("file.dsk_path={}/", disk.parent().unwrap().display())
    );
    // What the stand-in wrote went to the kept disk, not to the original.
    let saved = std::fs::read(disk).unwrap();
    assert!(saved.starts_with(&before) && saved.ends_with(b"changed\n"));
    // No user config was created beside the program.
    assert!(!f.program.parent().unwrap().join("cap32.cfg").exists());
    // A repeat launch is fresh and works the same way.
    let mut again = f.launch().unwrap();
    assert_ne!(again.workspace, launched.workspace);
    assert_eq!(wait(&mut again), Some(0));
    assert_eq!(wait_cleanup(&again), CleanupOutcome::Removed);
    assert_eq!(std::fs::read(&f.game).unwrap(), before);
}

#[test]
fn without_a_catalogue_identity_nothing_starts() {
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join("ran");
    let f = Fixture::complete(&format!("touch '{}'\nexit 0", marker.display()));
    let refused = f
        .launch_with(|_, _, _| Err("no catalogue match".into()))
        .err()
        .unwrap();
    assert!(
        matches!(&refused, Caprice32LaunchRefusal::Game(text) if text.contains("catalogue-verified")),
        "{refused}"
    );
    // A catalogue match for other bytes, or for another game, is refused.
    let other_bytes = f
        .launch_with(|_, _, _| matched(KEY, &[7; 32]))
        .err()
        .unwrap();
    assert!(matches!(other_bytes, Caprice32LaunchRefusal::Game(_)));
    let other_game = f
        .launch_with(|_, sha, _| matched("tosec-cpc:other", sha))
        .err()
        .unwrap();
    assert!(matches!(other_game, Caprice32LaunchRefusal::Game(_)));
    // RetroArch's launch-only key can never become an identity.
    assert!(matched("unverified:x:1", &[0; 32]).is_err());
    // A catalogue answer with no digest to compare is no identity at all.
    assert!(
        VerifiedCpcIdentity::from_catalogue_match(KEY.into(), "sha1".into(), " ".into()).is_err()
    );
    assert!(!is_identity_key("unverified:side-a:1111222233334444"));
    let offered = f.offered();
    assert!(matches!(
        verify_selected_cpc(&f.game, "unverified:side-a:1111", &offered, catalogue),
        Err(Caprice32LaunchRefusal::Game(_))
    ));
    assert!(!marker.exists(), "nothing ran");
}

#[test]
fn a_game_changed_after_offer_or_with_the_wrong_header_is_refused() {
    let f = Fixture::complete("exit 0");
    let offered = f.offered();
    // Same size, new bytes: identity no longer matches what was offered.
    std::thread::sleep(Duration::from_millis(20));
    let mut bytes = dsk_bytes();
    bytes[100] = 0x99;
    std::fs::write(&f.game, &bytes).unwrap();
    assert!(matches!(
        verify_selected_cpc(&f.game, KEY, &offered, catalogue),
        Err(Caprice32LaunchRefusal::Game(text)) if text.contains("changed since Play was offered")
    ));
    // A file whose header does not match its suffix is not handed over,
    // even with a (test) catalogue match.
    std::fs::write(&f.game, vec![0u8; 4096]).unwrap();
    assert!(matches!(
        verify_selected_cpc(&f.game, KEY, &f.offered(), catalogue),
        Err(Caprice32LaunchRefusal::Game(text)) if text.contains("container header")
    ));
    // Other suffixes are not launched at all.
    let sna = f.root().join("Game.sna");
    std::fs::write(&sna, dsk_bytes()).unwrap();
    let offered = CapturedFileIdentity::capture(&std::fs::metadata(&sna).unwrap());
    assert!(verify_selected_cpc(&sna, KEY, &offered, catalogue).is_err());
}

/// #753 acceptance: a catalogue-verified DSK written by an older tool
/// ("MV - CPCEMU / 04 Feb 96 ...") was refused as having the wrong header.
#[test]
fn an_older_standard_dsk_header_is_accepted_at_click_time() {
    let f = Fixture::complete("exit 0");
    let mut bytes = dsk_bytes();
    bytes[..34].fill(0);
    bytes[..29].copy_from_slice(b"MV - CPCEMU / 04 Feb 96 15:15");
    std::fs::write(&f.game, &bytes).unwrap();
    assert!(verify_selected_cpc(&f.game, KEY, &f.offered(), catalogue).is_ok());
}

#[test]
fn a_symlinked_game_path_is_refused() {
    let f = Fixture::complete("exit 0");
    let link = f.root().join("Linked.dsk");
    symlink(&f.game, &link).unwrap();
    let offered = CapturedFileIdentity::capture(&std::fs::symlink_metadata(&link).unwrap());
    assert!(matches!(
        verify_selected_cpc(&link, KEY, &offered, catalogue),
        Err(Caprice32LaunchRefusal::Game(_))
    ));
}

#[test]
fn a_program_replaced_or_moved_after_offer_is_refused_at_click_time() {
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join("ran");
    let f = Fixture::complete("exit 0");
    let resolution = f.resolution();
    let profile_id = resolution.profile_id().unwrap();
    let offered_exe = resolution.executable_identity.unwrap();
    // Replaced in place after the offer (a new inode).
    let replacement = f.root().join("install/cap32.new");
    write_program(
        &replacement,
        &format!("touch '{}'\nexit 0", marker.display()),
    );
    std::fs::rename(&replacement, &f.program).unwrap();
    assert!(matches!(
        f.launch_as(&profile_id, &offered_exe, catalogue),
        Err(Caprice32LaunchRefusal::Setup(text)) if text.contains("program changed")
    ));
    // A different selected program has a different profile id.
    let fresh = f.resolution();
    assert!(matches!(
        f.launch_as(
            "caprice32:0000000000000000",
            &fresh.executable_identity.unwrap(),
            catalogue
        ),
        Err(Caprice32LaunchRefusal::Setup(_))
    ));
    assert!(!marker.exists(), "the replaced program never ran");
}

#[test]
fn withdrawn_acknowledgement_or_an_unreadable_setup_refuses() {
    let f = Fixture::complete("exit 0");
    let resolution = f.resolution();
    let mut setup = f.setup();
    setup.disposable_session_acknowledged = false;
    save_setup(&f.paths.setup_file, &setup).unwrap();
    assert!(matches!(
        f.launch_as(
            &resolution.profile_id().unwrap(),
            &resolution.executable_identity.unwrap(),
            catalogue
        ),
        Err(Caprice32LaunchRefusal::Setup(_))
    ));
    std::fs::write(&f.paths.setup_file, b"{ not json").unwrap();
    assert!(load_setup(&f.paths.setup_file).is_err());
    std::fs::write(&f.paths.setup_file, br#"{"version":1,"surprise":true}"#).unwrap();
    assert!(
        load_setup(&f.paths.setup_file).is_err(),
        "unknown fields refused"
    );
}

#[test]
fn an_unavailable_workspace_is_a_readable_refusal() {
    let f = Fixture::complete("exit 0");
    let resolution = f.resolution();
    let refused = launch_selected_cpc(
        &f.paths,
        None,
        &resolution.profile_id().unwrap(),
        &resolution.executable_identity.unwrap(),
        &f.game,
        KEY,
        &f.offered(),
        catalogue,
        || SandboxManager::open(&f.root().join("no-such-base")),
    )
    .err()
    .unwrap();
    assert!(
        matches!(refused, Caprice32LaunchRefusal::Workspace(_)),
        "{refused}"
    );
}

/// The catalogue check may read the file itself. A file replaced between
/// the launch's own hash and that check is refused, whatever it answered.
#[test]
fn a_game_replaced_during_the_catalogue_check_is_refused() {
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join("ran");
    let f = Fixture::complete(&format!("touch '{}'\nexit 0", marker.display()));
    let game = f.game.clone();
    let refused = f
        .launch_with(move |_, sha, _| {
            let replacement = game.with_extension("new");
            std::fs::write(&replacement, dsk_bytes()).unwrap();
            std::fs::rename(&replacement, &game).unwrap();
            matched(KEY, sha)
        })
        .err()
        .unwrap();
    assert!(
        matches!(&refused, Caprice32LaunchRefusal::Game(text) if text.contains("changed while")),
        "{refused}"
    );
    assert!(!marker.exists(), "nothing ran");
}

/// Review B1: the click-time catalogue answer comes from saved evidence
/// (size and modification second), so a same-size disk swapped in within
/// that second still "verifies". The launch must compare the catalogue's
/// listed digest with the bytes it reads and refuses them; the unchanged
/// file launches. Real scan, audit and database recheck; no stand-in.
#[test]
fn a_same_size_same_second_swap_is_refused_by_saved_evidence_and_by_the_byte_comparison() {
    use crate::database::tosec_disk_identity_tests::CpcCatalogueLab;
    let lab = CpcCatalogueLab::new("SOMEGAME");
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join("ran");
    let mut f = Fixture::complete(&format!("touch '{}'\nexit 0", marker.display()));
    f.game = lab.disk.clone();
    let resolution = f.resolution();
    let profile_id = resolution.profile_id().unwrap_or_default();
    let executable = resolution.executable_identity.unwrap();
    let identify = |path: &Path, _: &[u8; 32], _: u64| {
        VerifiedCpcIdentity::from_tosec_match(lab.recheck(path, &lab.game_key)?)
    };

    // The unchanged, catalogued file launches.
    let mut launched = f
        .launch_keyed(&profile_id, &executable, &lab.game_key, identify)
        .unwrap();
    assert_eq!(wait(&mut launched), Some(0));
    assert!(marker.exists());
    wait_cleanup(&launched);
    std::fs::remove_file(&marker).unwrap();
    let original = std::fs::read(&lab.disk).unwrap();

    // What the saved evidence says while the file is still the catalogued one.
    let saved = lab.recheck(&lab.disk, &lab.game_key).unwrap();

    // Another disk of the same size written in place (as `cp -p` does),
    // keeping the modification time.
    let modified = std::fs::metadata(&lab.disk).unwrap().modified().unwrap();
    let other = CpcCatalogueLab::image("OTHERGAM");
    assert_eq!(other.len(), original.len());
    assert_ne!(other, original);
    std::fs::write(&lab.disk, &other).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&lab.disk)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    // An ordinary rewrite does not get past the saved evidence, so the
    // production path refuses the launch...
    assert!(lab.recheck(&lab.disk, &lab.game_key).is_err());
    assert!(
        f.launch_keyed(&profile_id, &executable, &lab.game_key, identify)
            .is_err()
    );
    assert!(!marker.exists(), "the emulator never ran");
    // ...and where the saved evidence could not see a swap (its earlier
    // answer taken as still current), the launch compares the listed digest
    // with the bytes it reads.
    let blind =
        |_: &Path, _: &[u8; 32], _: u64| VerifiedCpcIdentity::from_tosec_match(saved.clone());
    let refused = f
        .launch_keyed(&profile_id, &executable, &lab.game_key, blind)
        .err()
        .unwrap();
    assert!(
        matches!(&refused, Caprice32LaunchRefusal::Game(text) if text.contains("catalogue-verified entry lists")),
        "{refused}"
    );
    assert!(!marker.exists(), "the emulator never ran");
    // Nothing was written to the swapped file.
    assert_eq!(std::fs::read(&lab.disk).unwrap(), other);
}

/// Defect 1 at 9c0916a4: a game below a followed folder link is read at its
/// real file and launched; the real file is never written.
#[test]
fn a_game_below_a_folder_link_launches_and_its_real_file_is_unchanged() {
    let mut f = Fixture::complete("exit 0");
    let root = f.root();
    std::fs::create_dir_all(root.join("store")).unwrap();
    let real = root.join("store/Game (Side A).dsk");
    std::fs::rename(&f.game, &real).unwrap();
    std::fs::create_dir_all(root.join("library")).unwrap();
    symlink(root.join("store"), root.join("library/Amstrad CPC")).unwrap();
    f.game = root.join("library/Amstrad CPC/Game (Side A).dsk");
    let before = std::fs::read(&real).unwrap();

    let mut launched = f.launch().unwrap();

    assert_eq!(wait(&mut launched), Some(0));
    assert_eq!(std::fs::read(&real).unwrap(), before);
}
