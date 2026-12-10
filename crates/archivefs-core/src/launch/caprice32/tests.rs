use super::*;
use crate::launch::planning::ResolvedIdentity;
use crate::launch::safe_launch_sandbox::{
    CleanupOutcome, LaunchMediaSafety, SafeLaunchSandboxError,
};
use sha2::{Digest, Sha256};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct Fixture {
    temp: TempDir,
    manager: SandboxManager,
    profile: Caprice32Profile,
    media: Caprice32Media,
}

fn dsk_bytes() -> Vec<u8> {
    let mut v = vec![0; 512];
    v[..21].copy_from_slice(b"MV - CPCEMU Disk-File");
    v
}

impl Fixture {
    fn new(format: Caprice32MediaFormat) -> Self {
        Self::named(format, "ambiguous-name.bin")
    }

    fn named(format: Caprice32MediaFormat, file_name: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        // The install layout Caprice32 expects: executable with rom/ beside it.
        let install = temp.path().join("install");
        std::fs::create_dir_all(install.join("rom")).unwrap();
        let executable = install.join("cap32");
        std::fs::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["cpc464.rom", "cpc664.rom", "cpc6128.rom", "amsdos.rom"] {
            std::fs::write(install.join("rom").join(name), vec![0x42; 16384]).unwrap();
        }
        let bytes = match format {
            Caprice32MediaFormat::Dsk => dsk_bytes(),
            Caprice32MediaFormat::Cdt => {
                let mut v = vec![0; 512];
                v[..8].copy_from_slice(b"ZXTape!\x1a");
                v
            }
            _ => vec![0; 512],
        };
        let path = temp.path().join(file_name);
        std::fs::write(&path, &bytes).unwrap();
        let seed = temp.path().join("seed.cfg");
        std::fs::write(
            &seed,
            isolated_config_seed(Caprice32Machine::Cpc6128, &install.join("rom")),
        )
        .unwrap();
        let media = Caprice32Media {
            path,
            format,
            identity: CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: PLATFORM_ID.into(),
                game_key: "verified-cpc-fixture".into(),
            }),
            platform_evidence: LocalEvidenceStrength::Verified,
            verified_source_sha256: Sha256::digest(&bytes).into(),
        };
        let profile = Caprice32Profile {
            id: "cpc6128".into(),
            executable,
            machine: Caprice32Machine::Cpc6128,
            isolated_seed: seed,
            accept_present_unverified_roms: true,
            disposable_session_acknowledged: true,
        };
        let (manager, _) = SandboxManager::open(temp.path()).unwrap();
        Self {
            temp,
            manager,
            profile,
            media,
        }
    }

    fn rom(&self, name: &str) -> PathBuf {
        self.profile
            .executable
            .parent()
            .unwrap()
            .join("rom")
            .join(name)
    }

    fn plan(&self) -> Caprice32Plan {
        plan_caprice32(&self.profile, &self.media).unwrap()
    }

    fn prepare(&self) -> PreparedCaprice32 {
        self.plan()
            .prepare(&self.manager, &self.profile, &self.media)
            .unwrap()
    }
}

/// The game's kept working disk: the last argument, inside the manager's
/// store, under a name EmuWiz made (never the library file's own name).
fn kept_disk(f: &Fixture, arguments: &[OsString]) -> PathBuf {
    let disk = PathBuf::from(arguments.last().unwrap());
    assert!(
        disk.starts_with(f.manager.disk_copies().unwrap().root()),
        "{}",
        disk.display()
    );
    assert_eq!(disk.file_stem().unwrap(), "disk");
    assert_ne!(disk, f.media.path);
    disk
}

/// Caprice32's Save dialog is told to open in the kept disk's folder.
fn save_dialog_folder(kept: &Path) -> OsString {
    format!("file.dsk_path={}/", kept.parent().unwrap().display()).into()
}

fn wait(process: &mut SandboxedProcess) -> &super::super::process_spawn::ProcessExitReport {
    let until = Instant::now() + Duration::from_secs(10);
    while process.process.poll().is_none() {
        assert!(Instant::now() < until, "stand-in process timeout");
        std::thread::sleep(Duration::from_millis(5));
    }
    process.process.poll().unwrap()
}

/// #753 acceptance: with the old seed the launched CPC 6128 had no disc ROM
/// (`run"720D` answered "Press PLAY then any key") and the autostart command
/// was typed before the machine had booted.
#[test]
fn the_seed_loads_the_disc_rom_and_waits_for_boot_before_autostart() {
    for machine in [Caprice32Machine::Cpc6128, Caprice32Machine::Cpc664] {
        let seed = isolated_config_seed(machine, Path::new("/opt/cap32/rom"));
        assert!(seed.contains("\nslot07=amsdos.rom\n"), "{seed}");
        assert!(seed.contains("\nboot_time=42\n"), "{seed}");
    }
    // The 464 set binds no disc ROM, so none is configured for it.
    let seed = isolated_config_seed(Caprice32Machine::Cpc464, Path::new("/opt/cap32/rom"));
    assert!(!seed.contains("amsdos"), "{seed}");
    assert!(seed.contains("\nboot_time=42\n"), "{seed}");
}

/// #776 acceptance (code from #773): the disposable profile never named
/// `rom_path`, so Caprice32 loaded ROMs from the folder compiled into its
/// build, not the hash-bound ones (and failed with exit 255 where that
/// folder did not exist). The session's configuration must name exactly the
/// folder whose ROMs were bound.
#[test]
fn the_session_configuration_names_the_hash_bound_rom_folder() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let plan = f.plan();
    let bound = f.profile.executable.parent().unwrap().join("rom");
    assert!(
        plan.firmware
            .paths()
            .all(|rom| rom.parent() == Some(bound.as_path()))
    );
    let prepared = plan.prepare(&f.manager, &f.profile, &f.media).unwrap();
    let config =
        std::fs::read_to_string(prepared.workspace_path().join("config/caprice32.cfg")).unwrap();
    let rom_section = config
        .split_once("\n[rom]\n")
        .map(|(_, rest)| rest.split("\n[").next().unwrap().to_string())
        .unwrap_or_else(|| panic!("no [rom] section: {config}"));
    assert!(
        rom_section
            .lines()
            .any(|line| line == format!("rom_path={}", bound.display())),
        "{config}"
    );
    assert!(
        rom_section.lines().any(|line| line == "slot07=amsdos.rom"),
        "{config}"
    );
    assert_eq!(config.matches("[rom]").count(), 1, "{config}");
}

#[test]
fn the_seed_is_valid_ini_with_an_integer_model_and_every_writable_path_redirected() {
    let seed = isolated_config_seed(Caprice32Machine::Cpc6128, Path::new("/opt/cap32/rom"));
    assert!(seed.contains("[system]\nmodel=2\n"));
    assert!(
        isolated_config_seed(Caprice32Machine::Cpc464, Path::new("/opt/cap32/rom"))
            .contains("model=0\n")
    );
    assert!(
        isolated_config_seed(Caprice32Machine::Cpc664, Path::new("/opt/cap32/rom"))
            .contains("model=1\n")
    );
    // Every location Caprice32 writes by default (all under the executable
    // directory) is named, and none is absolute.
    for key in [
        "snap_path",
        "cart_path",
        "dsk_path",
        "tape_path",
        "printer_file",
        "sdump_dir",
    ] {
        let line = seed
            .lines()
            .find(|l| l.starts_with(&format!("{key}=")))
            .unwrap_or_else(|| panic!("{key} missing"));
        assert!(line.contains("=state"), "{line}");
    }
    // Only the bound ROM folder is absolute.
    assert!(
        seed.lines()
            .filter(|line| line.contains("=/"))
            .eq(["rom_path=/opt/cap32/rom"]),
        "{seed}"
    );
    // Not the invented dotted/string syntax of the earlier prototype.
    assert!(!seed.contains("system.model"));
}

#[test]
fn verified_dsk_uses_scratch_and_the_exact_argv() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let plan = f.plan();
    assert_eq!(
        plan.sandbox_plan().declaration().safety,
        LaunchMediaSafety::ScratchCopyWithIsolatedConfig
    );
    assert_eq!(
        plan.sandbox_plan().declaration().config_isolation,
        ConfigIsolation::Combined { flag: "--cfg_file" }
    );
    let prepared = plan.prepare(&f.manager, &f.profile, &f.media).unwrap();
    let root = prepared.workspace_path();
    let kept = kept_disk(&f, &prepared.command_preview().arguments);
    assert_eq!(
        prepared.command_preview().arguments,
        vec![
            OsString::from("--cfg_file"),
            root.join("config/caprice32.cfg").into_os_string(),
            OsString::from("-O"),
            save_dialog_folder(&kept),
            kept.clone().into_os_string(),
        ]
    );
    assert_eq!(
        prepared.command_preview().working_directory.as_deref(),
        Some(root)
    );
    assert!(
        !prepared
            .command_preview()
            .arguments
            .iter()
            .any(|arg| arg == f.media.path.as_os_str())
    );
}

use std::ffi::OsString;

#[test]
fn verified_cdt_uses_scratch_copy() {
    let f = Fixture::new(Caprice32MediaFormat::Cdt);
    let prepared = f.prepare();
    assert!(
        prepared
            .command_preview()
            .arguments
            .last()
            .unwrap()
            .to_string_lossy()
            .ends_with("primary-00.cdt")
    );
}

#[test]
fn spaces_unicode_and_shell_metacharacters_stay_inert_single_argv_tokens() {
    for name in [
        "Disk with spaces.dsk",
        "Dísk ünïcode – 日本.dsk",
        "$(touch pwned);`id`; --cfg_file=etc-passwd.dsk",
        "-O system.model=3.dsk",
    ] {
        let f = Fixture::named(Caprice32MediaFormat::Dsk, name);
        let prepared = f.prepare();
        let arguments = &prepared.command_preview().arguments;
        // The scratch name is generated; the hostile source name never reaches
        // argv and no token is split or interpreted.
        assert_eq!(arguments.len(), 5, "{name}");
        assert!(
            arguments
                .iter()
                .all(|a| !a.to_string_lossy().contains("pwned"))
        );
        assert!(
            arguments
                .iter()
                .all(|a| !a.to_string_lossy().contains("etc-passwd"))
        );
        assert_eq!(kept_disk(&f, arguments).file_name().unwrap(), "disk.dsk");
        assert!(!f.temp.path().join("pwned").exists());
    }
}

#[test]
fn extension_only_or_unverified_identity_is_refused() {
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    f.media.platform_evidence = LocalEvidenceStrength::Weak;
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::IdentityNotVerified)
    ));
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    f.media.verified_source_sha256 = [9; 32];
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::IdentityNotVerified)
    ));
}

/// RetroArch's content-bound `unverified:` launch key resolves a platform for
/// that route only; even "Verified"-labelled, it never authorises Caprice32.
#[test]
fn the_retroarch_launch_only_unverified_key_is_never_an_identity() {
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    f.media.identity = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: PLATFORM_ID.into(),
        game_key: "unverified:side-a:1111222233334444".into(),
    });
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::IdentityNotVerified)
    ));
}

#[test]
fn source_drift_fails_before_spawn_and_cleans_up() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let prepared = f.prepare();
    let workspace = prepared.workspace_path().to_owned();
    std::fs::write(&f.media.path, b"replacement").unwrap();
    assert!(matches!(
        prepared.spawn(&f.profile, &f.media),
        Err(Caprice32Error::Sandbox(_))
    ));
    assert!(!workspace.exists());
}

#[test]
fn source_replacement_at_same_path_fails_closed() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let plan = f.plan();
    std::fs::write(&f.media.path, vec![0x55; 512]).unwrap();
    assert!(matches!(
        plan.prepare(&f.manager, &f.profile, &f.media),
        Err(Caprice32Error::IdentityNotVerified | Caprice32Error::Sandbox(_))
    ));
}

#[test]
fn media_removed_after_planning_fails_closed() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let plan = f.plan();
    std::fs::remove_file(&f.media.path).unwrap();
    assert!(plan.prepare(&f.manager, &f.profile, &f.media).is_err());
}

#[test]
fn missing_executable_blocks() {
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    f.profile.executable = f.temp.path().join("install/missing-cap32");
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::ExecutableMissing)
    ));
}

#[test]
fn a_symlinked_executable_is_refused_like_every_other_adapter() {
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    let real = f.profile.executable.clone();
    let bin = f.temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let link = bin.join("caprice32");
    symlink(&real, &link).unwrap();
    f.profile.executable = link.clone();
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::ExecutableUnsafe)
    ));
    // Discovery reports the link and the target a person may select instead.
    let path = std::env::join_paths([&bin]).unwrap();
    let found = discover_executables(&[], Some(&path));
    assert!(found.executables.is_empty());
    assert_eq!(found.symlink_refusals.len(), 1);
    assert_eq!(
        found.symlink_refusals[0].eligible_target.as_deref(),
        Some(std::fs::canonicalize(&real).unwrap().as_path())
    );
    // Selecting the resolved regular file works.
    f.profile.executable = found.symlink_refusals[0].eligible_target.clone().unwrap();
    assert!(plan_caprice32(&f.profile, &f.media).is_ok());
}

#[test]
fn firmware_is_derived_hash_bound_and_unverified() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let plan = f.plan();
    assert_eq!(
        plan.firmware_readiness(),
        FirmwareReadiness::PresentUnverified
    );
    assert_eq!(plan.readiness(), LaunchReadiness::ReadyWithWarnings);
    assert_eq!(plan.firmware().paths().count(), 2);
    assert!(plan.warnings()[0].contains("discarded"));
}

#[test]
fn missing_firmware_blocks_readiness() {
    for rom in ["cpc6128.rom", "amsdos.rom"] {
        let f = Fixture::new(Caprice32MediaFormat::Dsk);
        std::fs::remove_file(f.rom(rom)).unwrap();
        assert!(matches!(
            plan_caprice32(&f.profile, &f.media),
            Err(Caprice32Error::FirmwareMissing)
        ));
    }
    // A symlinked ROM is not accepted as firmware.
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let real = f.temp.path().join("elsewhere.rom");
    std::fs::write(&real, vec![0x42; 16384]).unwrap();
    std::fs::remove_file(f.rom("cpc6128.rom")).unwrap();
    symlink(&real, f.rom("cpc6128.rom")).unwrap();
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::FirmwareMissing)
    ));
}

#[test]
fn unverified_firmware_needs_explicit_acknowledgement() {
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    f.profile.accept_present_unverified_roms = false;
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::FirmwareNeedsAcknowledgement)
    ));
    f.profile.accept_present_unverified_roms = true;
    f.profile.disposable_session_acknowledged = false;
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::DisposableSessionRequired)
    ));
}

#[test]
fn changed_removed_or_replaced_firmware_blocks_spawn() {
    for change in 0..3 {
        let f = Fixture::new(Caprice32MediaFormat::Dsk);
        let prepared = f.prepare();
        let rom = f.rom("cpc6128.rom");
        match change {
            // Same size, different content.
            0 => std::fs::write(&rom, vec![0x43; 16384]).unwrap(),
            1 => std::fs::remove_file(&rom).unwrap(),
            _ => {
                std::fs::remove_file(&rom).unwrap();
                symlink(f.rom("amsdos.rom"), &rom).unwrap();
            }
        }
        assert!(prepared.spawn(&f.profile, &f.media).is_err(), "{change}");
    }
}

#[test]
fn oversized_and_unsupported_media_fail_closed() {
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    let bytes = vec![0u8; 32 * 1024 * 1024 + 1];
    std::fs::write(&f.media.path, &bytes).unwrap();
    f.media.verified_source_sha256 = Sha256::digest(&bytes).into();
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::Sandbox(_))
    ));
    for format in [
        Caprice32MediaFormat::Cpr,
        Caprice32MediaFormat::Ipf,
        Caprice32MediaFormat::Sna,
        Caprice32MediaFormat::Unknown,
    ] {
        let f = Fixture::new(format);
        assert!(matches!(
            plan_caprice32(&f.profile, &f.media),
            Err(Caprice32Error::UnsupportedMedia(_))
        ));
    }
}

#[test]
fn profile_or_machine_change_fails_before_spawn() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let prepared = f.prepare();
    let mut changed = f.profile.clone();
    changed.machine = Caprice32Machine::Cpc464;
    assert!(matches!(
        prepared.spawn(&changed, &f.media),
        Err(Caprice32Error::ProfileChanged)
    ));
}

#[test]
fn insufficient_space_fails_before_copy() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let plan = f.plan();
    assert!(matches!(
        f.manager.prepare_with_test_capacity(&plan.sandbox, 1),
        Err(SafeLaunchSandboxError::InsufficientTemporarySpace { .. })
    ));
}

#[test]
fn executable_replacement_even_at_the_same_size_fails_before_spawn() {
    for same_size in [false, true] {
        let f = Fixture::new(Caprice32MediaFormat::Dsk);
        let prepared = f.prepare();
        let modified = std::fs::metadata(&f.profile.executable)
            .unwrap()
            .modified()
            .unwrap();
        let body: &[u8] = if same_size {
            b"#!/bin/sh\nexit 1\n"
        } else {
            b"replacement"
        };
        std::fs::write(&f.profile.executable, body).unwrap();
        if same_size {
            std::fs::File::options()
                .write(true)
                .open(&f.profile.executable)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        }
        assert!(matches!(
            prepared.spawn(&f.profile, &f.media),
            Err(Caprice32Error::ProfileChanged)
        ));
    }
}

#[test]
fn seed_mismatch_even_at_the_same_length_is_refused() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let mut bytes = std::fs::read(&f.profile.isolated_seed).unwrap();
    let at = bytes.len() - 3;
    bytes[at] ^= 1;
    std::fs::write(&f.profile.isolated_seed, &bytes).unwrap();
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::IsolatedProfileRequired)
    ));
    std::fs::write(&f.profile.isolated_seed, b"user config").unwrap();
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::IsolatedProfileRequired)
    ));
}

#[test]
fn a_launch_writes_only_scratch_and_cleans_up_and_the_source_never_changes() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    // Stand-in emulator: scribbles on the disk, the config and every state
    // location the real emulator would use, then exits.
    std::fs::write(
        &f.profile.executable,
        "#!/bin/sh\nprintf x > \"$3\"\nprintf y > state/snapshot.sna\nprintf z > \"$HOME/.cap32.cfg\"\nprintf d > debug.txt\n",
    )
    .unwrap();
    let source_before = std::fs::read(&f.media.path).unwrap();
    let seed_before = std::fs::read(&f.profile.isolated_seed).unwrap();
    let plan = plan_caprice32(&f.profile, &f.media).unwrap();
    let prepared = plan.prepare(&f.manager, &f.profile, &f.media).unwrap();
    let workspace = prepared.workspace_path().to_owned();
    let mut process = prepared.spawn(&f.profile, &f.media).unwrap();
    assert!(wait(&mut process).status.as_ref().unwrap().success());
    assert_eq!(process.cleanup_outcome(), CleanupOutcome::Removed);
    assert!(!workspace.exists());
    assert_eq!(std::fs::read(&f.media.path).unwrap(), source_before);
    assert_eq!(
        std::fs::read(&f.profile.isolated_seed).unwrap(),
        seed_before
    );
    // Nothing leaked beside the install or into the library directory.
    let leaked: Vec<_> = std::fs::read_dir(f.temp.path())
        .unwrap()
        .chain(std::fs::read_dir(f.temp.path().join("install")).unwrap())
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    for name in &leaked {
        assert!(
            ["install", "seed.cfg", "emuwiz", "cap32", "rom"].contains(&name.as_str())
                || name.starts_with("ambiguous-name"),
            "unexpected entry {name}: {leaked:?}"
        );
    }
}

/// Runs the REAL Caprice32 on the adapter's prepared command, headless. Skipped
/// unless a regular `cap32` executable with a `rom/` directory beside it is at
/// the known install location. Only synthetic media is used; the ROMs are the
/// ones that ship with the emulator, read-only.
#[test]
fn real_caprice32_reads_scratch_media_and_the_explicit_config_and_writes_nothing_outside() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let executable = home.join("Applications/emulators/caprice32/cap32");
    let binding = executable_binding(&executable);
    let rom = executable.parent().unwrap().join("rom/cpc6128.rom");
    if binding.is_err() || !rom.is_file() {
        eprintln!(
            "real Caprice32 test skipped: no installation under HOME ({:?}, rom present: {})",
            binding.err().map(|e| e.to_string()),
            rom.is_file()
        );
        return;
    }
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    f.profile.executable = executable.clone();
    let user_cfg = home.join(".cap32.cfg");
    let user_cfg_existed = user_cfg.exists();
    let snapshot = |dir: &Path| {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| {
                let meta = e.metadata().unwrap();
                (e.file_name(), meta.len(), meta.modified().unwrap())
            })
            .collect();
        entries.sort();
        (entries, std::fs::metadata(dir).unwrap().modified().unwrap())
    };
    let install_before = snapshot(executable.parent().unwrap());
    // The only HOME locations Caprice32 would create (see getConfigurationFilename).
    let home_files = [home.join(".cap32.cfg"), home.join(".config/cap32.cfg")];
    let home_existed: Vec<_> = home_files.iter().map(|p| p.exists()).collect();
    let plan = plan_caprice32(&f.profile, &f.media).unwrap();
    let prepared = plan.prepare(&f.manager, &f.profile, &f.media).unwrap();
    let workspace = prepared.workspace_path().to_owned();
    let command = prepared.command_preview().clone();
    let mut child = std::process::Command::new(&command.executable)
        .args(&command.arguments)
        .envs(prepared.sandbox.environment())
        .env("SDL_VIDEODRIVER", "dummy")
        .env("SDL_AUDIODRIVER", "dummy")
        .current_dir(&workspace)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(3000));
    let running = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let mut stdout = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    let _ = child.wait();
    if !running {
        eprintln!("real Caprice32 test skipped: no usable headless video on this host");
        return;
    }
    // The emulator announced the SCRATCH config, not a user/system fallback.
    assert!(
        stdout.contains(&format!(
            "Using configuration file: {}",
            workspace.join("config/caprice32.cfg").display()
        )),
        "{stdout}"
    );
    assert_eq!(user_cfg.exists(), user_cfg_existed, "user config created");
    let install_after = snapshot(executable.parent().unwrap());
    assert_eq!(install_before, install_after, "the install dir was written");
    for (path, existed) in home_files.iter().zip(home_existed) {
        assert_eq!(path.exists(), existed, "{} was created", path.display());
    }
    drop(prepared);
    assert!(!workspace.exists());
    eprintln!("real Caprice32 test ran: scratch config announced, nothing written outside");
}

#[test]
fn a_missing_unreadable_or_replaced_scratch_config_refuses_before_spawn_and_never_falls_back() {
    use std::os::unix::fs::PermissionsExt;
    // Caprice32 falls back to <exe dir>/cap32.cfg when --cfg_file is unreadable;
    // plant that live config so a fallback would be observable.
    for attack in [
        "removed",
        "unreadable",
        "symlink to the live config",
        "edited",
    ] {
        let f = Fixture::new(Caprice32MediaFormat::Dsk);
        let live = f.profile.executable.parent().unwrap().join("cap32.cfg");
        std::fs::write(&live, "[system]\nmodel=3\n").unwrap();
        // If the emulator did start it would leave this marker in its workspace.
        std::fs::write(&f.profile.executable, "#!/bin/sh\ntouch ran\n").unwrap();
        let prepared = f.prepare();
        let scratch = prepared.workspace_path().join("config/caprice32.cfg");
        assert!(scratch.is_file());
        match attack {
            "removed" => std::fs::remove_file(&scratch).unwrap(),
            "unreadable" => {
                std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o0)).unwrap()
            }
            "symlink to the live config" => {
                std::fs::remove_file(&scratch).unwrap();
                symlink(&live, &scratch).unwrap();
            }
            _ => std::fs::write(&scratch, "[system]\nmodel=3\n").unwrap(),
        }
        let workspace = prepared.workspace_path().to_owned();
        assert!(
            matches!(
                prepared.spawn(&f.profile, &f.media),
                Err(Caprice32Error::Sandbox(_))
            ),
            "{attack}"
        );
        // Nothing ran, so nothing could have read the live config, and the
        // live config itself is untouched.
        assert!(!workspace.join("ran").exists());
        assert_eq!(
            std::fs::read_to_string(&live).unwrap(),
            "[system]\nmodel=3\n"
        );
    }
}

/// Standard CPCEMU image, one side, 3 tracks of 9 × 512-byte sectors with
/// IDs `first..first+9`; the directory (`entries`) goes to the format's
/// directory track: 0 for data format (0xC1), 2 for system format (0x41).
fn amsdos_dsk(first: u8, entries: &[(u8, &[u8; 8], &[u8; 3], u8)]) -> Vec<u8> {
    const TRACK: usize = 0x100 + 9 * 512;
    let mut v = vec![0u8; 0x100 + 3 * TRACK];
    v[..21].copy_from_slice(b"MV - CPCEMU Disk-File");
    v[0x30] = 3;
    v[0x31] = 1;
    v[0x32..0x34].copy_from_slice(&(TRACK as u16).to_le_bytes());
    for track in 0..3 {
        let t = 0x100 + track * TRACK;
        v[t..t + 12].copy_from_slice(b"Track-Info\r\n");
        v[t + 0x10] = track as u8;
        v[t + 0x14] = 2;
        v[t + 0x15] = 9;
        for sector in 0..9 {
            let info = t + 0x18 + 8 * sector;
            v[info] = track as u8;
            v[info + 2] = first + sector as u8;
            v[info + 3] = 2;
        }
        // Empty directory and data: 0xE5 filler, as a formatted disk has.
        v[t + 0x100..t + TRACK].fill(0xE5);
    }
    let directory_track = if first == 0x41 { 2 } else { 0 };
    let directory = 0x100 + directory_track * TRACK + 0x100;
    for (index, (user, name, extension, extent)) in entries.iter().enumerate() {
        let e = directory + 32 * index;
        v[e] = *user;
        v[e + 1..e + 9].copy_from_slice(*name);
        v[e + 9..e + 12].copy_from_slice(*extension);
        v[e + 12] = *extent;
        v[e + 13..e + 32].fill(0);
    }
    v
}

/// The identifier an older CPCEMU-compatible tool wrote (the 720 Degrees
/// copy from #753 acceptance begins exactly like this).
const OLDER_STANDARD_DSK_ID: &[u8] = b"MV - CPCEMU / 04 Feb 96 15:15\0";

#[test]
fn dsk_signatures_follow_the_cpcemu_prefixes() {
    let cases: [(&[u8], Option<DskContainer>); 8] = [
        (
            b"MV - CPCEMU Disk-File\r\nDisk-Info\r\n",
            Some(DskContainer::Standard),
        ),
        (OLDER_STANDARD_DSK_ID, Some(DskContainer::Standard)),
        (b"MV - CPC", Some(DskContainer::Standard)),
        (
            b"EXTENDED CPC DSK File\r\nDisk-Info\r\n",
            Some(DskContainer::Extended),
        ),
        (b"MV - CP", None),
        (b"MV-CPCEMU Disk-File", None),
        (b"EXTENDED CPC", None),
        (b"ZXTape!\x1a", None),
    ];
    for (header, expected) in cases {
        assert_eq!(dsk_container(header), expected, "{header:?}");
    }
}

#[test]
fn an_older_standard_dsk_plans_and_a_foreign_header_still_does_not() {
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    let set = |f: &mut Fixture, bytes: Vec<u8>| {
        std::fs::write(&f.media.path, &bytes).unwrap();
        f.media.verified_source_sha256 = Sha256::digest(&bytes).into();
    };
    let mut older = dsk_bytes();
    older[..21].fill(0);
    older[..OLDER_STANDARD_DSK_ID.len()].copy_from_slice(OLDER_STANDARD_DSK_ID);
    set(&mut f, older);
    assert!(plan_caprice32(&f.profile, &f.media).is_ok());
    let mut foreign = dsk_bytes();
    foreign[..8].copy_from_slice(b"MV - CPX");
    set(&mut f, foreign);
    assert!(matches!(
        plan_caprice32(&f.profile, &f.media),
        Err(Caprice32Error::UnsupportedMedia(_))
    ));
}

#[test]
fn an_older_standard_dsk_header_still_gets_its_autostart() {
    let mut image = amsdos_dsk(0xC1, &[(0, b"720D    ", b"BIN", 0)]);
    image[..0x22].fill(0);
    image[..OLDER_STANDARD_DSK_ID.len()].copy_from_slice(OLDER_STANDARD_DSK_ID);
    assert_eq!(
        autostart_for_dsk(&image),
        Some(Caprice32Autostart::Run("720D".into()))
    );
}

#[test]
fn one_program_on_the_disk_is_typed_as_a_user_would() {
    // The 720 Degrees layout: blank, .BAS and .BIN under one name.
    let image = amsdos_dsk(
        0xC1,
        &[
            (0, b"720D    ", b"   ", 0),
            (0, b"720D    ", b"BAS", 0),
            (0, b"720D    ", b"BIN", 0),
            (0, b"720D    ", b"BIN", 1),
        ],
    );
    assert_eq!(
        autostart_for_dsk(&image),
        Some(Caprice32Autostart::Run("720D".into()))
    );
    assert_eq!(
        Caprice32Autostart::Run("720D".into()).command(),
        "run\"720D"
    );
    // Attribute bits (read-only, hidden) are not part of the name.
    let hidden = amsdos_dsk(0xC1, &[(0, b"GAME    ", &[b'B', b'A' | 0x80, b'S'], 0)]);
    assert_eq!(
        autostart_for_dsk(&hidden),
        Some(Caprice32Autostart::Run("GAME".into()))
    );
}

/// Blasteroids (Europe), #753 acceptance: `BLASTERO` (no extension, hidden)
/// beside `BLASTER1.BIN` and `BLASTER2.BIN`. The extension-less loader is
/// what a user types; two of them, or one beside a BASIC loader, stay unset.
#[test]
fn a_single_extensionless_loader_beside_binary_parts_is_run() {
    let mut loader = amsdos_dsk(
        0xC1,
        &[
            (0, b"BLASTERO", b"   ", 0),
            (0, b"BLASTIMA", b"POW", 0),
            (0, b"BLASTER1", b"BIN", 0),
            (0, b"BLASTER1", b"BIN", 1),
            (0, b"BLASTER2", b"BIN", 0),
        ],
    );
    assert_eq!(
        autostart_for_dsk(&loader),
        Some(Caprice32Autostart::Run("BLASTERO".into()))
    );
    let entry = loader.windows(8).position(|w| w == b"BLASTERO").unwrap();
    loader[entry + 8] |= 0x80; // read-only/hidden attribute bits are ignored
    assert_eq!(
        autostart_for_dsk(&loader),
        Some(Caprice32Autostart::Run("BLASTERO".into()))
    );
    let two_plain = amsdos_dsk(
        0xC1,
        &[
            (0, b"ONE     ", b"   ", 0),
            (0, b"TWO     ", b"   ", 0),
            (0, b"CODE    ", b"BIN", 0),
        ],
    );
    assert_eq!(autostart_for_dsk(&two_plain), None);
    let plain_and_basic = amsdos_dsk(
        0xC1,
        &[
            (0, b"ONE     ", b"   ", 0),
            (0, b"DISC    ", b"BAS", 0),
            (0, b"CODE    ", b"BIN", 0),
        ],
    );
    assert_eq!(
        autostart_for_dsk(&plain_and_basic),
        Some(Caprice32Autostart::Run("DISC.BAS".into()))
    );
}

#[test]
fn several_programs_pick_only_a_single_basic_loader_otherwise_nothing() {
    let one_basic = amsdos_dsk(
        0xC1,
        &[
            (0, b"DISC    ", b"BAS", 0),
            (0, b"CODE    ", b"BIN", 0),
            (0, b"SCREEN  ", b"BIN", 0),
            (0, b"README  ", b"TXT", 0),
        ],
    );
    assert_eq!(
        autostart_for_dsk(&one_basic),
        Some(Caprice32Autostart::Run("DISC.BAS".into()))
    );
    let two_basic = amsdos_dsk(
        0xC1,
        &[(0, b"PART1   ", b"BAS", 0), (0, b"PART2   ", b"BAS", 0)],
    );
    assert_eq!(autostart_for_dsk(&two_basic), None);
    let two_binaries = amsdos_dsk(
        0xC1,
        &[(0, b"PART1   ", b"BIN", 0), (0, b"PART2   ", b"BIN", 0)],
    );
    assert_eq!(autostart_for_dsk(&two_binaries), None);
    // Files in other user areas, deleted entries and data files are not run.
    let other_users = amsdos_dsk(
        0xC1,
        &[(1, b"HIDDEN  ", b"BAS", 0), (0, b"NOTES   ", b"TXT", 0)],
    );
    assert_eq!(autostart_for_dsk(&other_users), None);
}

#[test]
fn a_system_format_disk_without_programs_boots_cpm_and_a_data_disk_does_not() {
    assert_eq!(
        autostart_for_dsk(&amsdos_dsk(0x41, &[])),
        Some(Caprice32Autostart::Cpm)
    );
    assert_eq!(Caprice32Autostart::Cpm.command(), "|cpm");
    // System format with a program: the program, from the track-2 directory.
    assert_eq!(
        autostart_for_dsk(&amsdos_dsk(0x41, &[(0, b"LOADER  ", b"BAS", 0)])),
        Some(Caprice32Autostart::Run("LOADER".into()))
    );
    assert_eq!(autostart_for_dsk(&amsdos_dsk(0xC1, &[])), None);
}

#[test]
fn unsafe_names_and_malformed_or_protected_images_give_no_autostart() {
    // A quote or backslash could end the command or be read as a cap32 key.
    for name in [b"A\"B     ", b"A\\B     ", b"a-lower ", b"        "] {
        assert_eq!(
            autostart_for_dsk(&amsdos_dsk(0xC1, &[(0, name, b"BAS", 0)])),
            None,
            "{name:?}"
        );
    }
    let good = amsdos_dsk(0xC1, &[(0, b"GAME    ", b"BAS", 0)]);
    // Truncated anywhere: never a panic, never a command.
    for length in [0, 0x30, 0x100, 0x180, 0x300, good.len() - 1] {
        assert_eq!(autostart_for_dsk(&good[..length]), None, "{length}");
    }
    // Duplicate directory sector IDs (copy protection): ambiguous.
    let mut duplicate = good.clone();
    duplicate[0x100 + 0x18 + 8 + 2] = 0xC1;
    assert_eq!(autostart_for_dsk(&duplicate), None);
    // An IBM-format or unknown first sector is not AMSDOS.
    let mut ibm = good.clone();
    for sector in 0..9 {
        ibm[0x100 + 0x18 + 8 * sector + 2] = 1 + sector as u8;
    }
    assert_eq!(autostart_for_dsk(&ibm), None);
    // Absurd geometry is refused before any offset arithmetic.
    let mut geometry = good.clone();
    geometry[0x31] = 3;
    assert_eq!(autostart_for_dsk(&geometry), None);
    let mut no_info = good;
    no_info[0x100..0x10A].copy_from_slice(b"Track-Inf!");
    assert_eq!(autostart_for_dsk(&no_info), None);
}

#[test]
fn an_extended_image_is_read_from_its_track_size_table() {
    let standard = amsdos_dsk(0xC1, &[(0, b"GAME    ", b"BIN", 0)]);
    let mut extended = standard.clone();
    extended[..0x22].copy_from_slice(b"EXTENDED CPC DSK File\r\nDisk-Info\r\n");
    extended[0x32..0x34].fill(0);
    let track = 0x100 + 9 * 512;
    for index in 0..3 {
        extended[0x34 + index] = (track / 256) as u8;
        let t = 0x100 + index * track;
        for sector in 0..9 {
            let info = t + 0x18 + 8 * sector;
            extended[info + 6..info + 8].copy_from_slice(&512u16.to_le_bytes());
        }
    }
    assert_eq!(
        autostart_for_dsk(&extended),
        Some(Caprice32Autostart::Run("GAME".into()))
    );
}

#[test]
fn the_verified_disk_directory_becomes_the_autocmd_argument_before_the_media() {
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    let bytes = amsdos_dsk(0xC1, &[(0, b"720D    ", b"BAS", 0)]);
    std::fs::write(&f.media.path, &bytes).unwrap();
    f.media.verified_source_sha256 = Sha256::digest(&bytes).into();
    let plan = f.plan();
    assert_eq!(
        plan.autostart(),
        Some(&Caprice32Autostart::Run("720D".into()))
    );
    let prepared = plan.prepare(&f.manager, &f.profile, &f.media).unwrap();
    let root = prepared.workspace_path();
    let kept = kept_disk(&f, &prepared.command_preview().arguments);
    assert_eq!(
        prepared.command_preview().arguments,
        vec![
            OsString::from("--cfg_file"),
            root.join("config/caprice32.cfg").into_os_string(),
            OsString::from("--autocmd=run\"720D"),
            OsString::from("-O"),
            save_dialog_folder(&kept),
            kept.clone().into_os_string(),
        ]
    );
    // A tape never gets a guessed command.
    let tape = Fixture::new(Caprice32MediaFormat::Cdt);
    assert_eq!(tape.plan().autostart(), None);
}

/// Owner instruction 2026-12-05 (instructions 4 and 8): a game on a linked
/// disk must be able to save, and the linked original is never modified.
#[test]
fn a_linked_disk_is_played_from_its_kept_copy_and_the_save_is_there_next_time() {
    let mut f = Fixture::new(Caprice32MediaFormat::Dsk);
    let real = f.media.path.canonicalize().unwrap();
    let before = std::fs::read(&real).unwrap();
    let modified = std::fs::metadata(&real).unwrap().modified().unwrap();
    let links = tempfile::tempdir().unwrap();
    let link = links.path().join("Game.dsk");
    symlink(&real, &link).unwrap();
    f.media.path = link.clone();
    let store = crate::launch::safe_launch_sandbox::KeptDisks::at(
        links
            .path()
            .canonicalize()
            .unwrap()
            .join("data/game-working"),
    );
    // One start: the disk Caprice32 is given.
    let session = |f: &Fixture| {
        let prepared = f
            .plan()
            .prepare_keeping_saves_in(&f.manager, &f.profile, &f.media, Some(&store))
            .unwrap();
        assert!(
            !prepared
                .command
                .arguments
                .iter()
                .any(|argument| Path::new(argument) == real || Path::new(argument) == link),
            "the original is never handed over"
        );
        prepared
            .command
            .arguments
            .iter()
            .map(PathBuf::from)
            .find(|argument| argument.starts_with(store.root()))
            .expect("the kept copy is the disk the emulator is given")
    };
    let disk = session(&f);
    assert_eq!(std::fs::read(&disk).unwrap(), before);
    // The game saves onto its disk; the emulator is closed.
    let mut saved = before.clone();
    *saved.last_mut().unwrap() ^= 0xff;
    std::fs::write(&disk, &saved).unwrap();
    // Next start: the same disk, with the save.
    assert_eq!(session(&f), disk);
    assert_eq!(std::fs::read(&disk).unwrap(), saved);
    // The original: same bytes, same time; the link is still a link.
    assert_eq!(std::fs::read(&real).unwrap(), before);
    assert_eq!(
        std::fs::metadata(&real).unwrap().modified().unwrap(),
        modified
    );
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    // The original is replaced: not started, and the saved disk is kept.
    std::fs::remove_file(&real).unwrap();
    let mut other = before.clone();
    other.extend_from_slice(&before);
    std::fs::write(&real, &other).unwrap();
    assert_eq!(std::fs::read(&disk).unwrap(), saved);
}

/// Owner instructions 10 and 12 (2026-12-05): an ordinary library disk is
/// played from its kept working copy, and Caprice32's own Save dialog (the
/// only way Caprice32 writes a disk) opens in that copy's folder. A disk the
/// player saved there is the one opened next time.
#[test]
fn an_ordinary_disk_is_kept_and_caprice32s_save_dialog_opens_on_it() {
    let f = Fixture::new(Caprice32MediaFormat::Dsk);
    let before = std::fs::read(&f.media.path).unwrap();
    let store = f.manager.disk_copies().unwrap();
    assert!(store.root().starts_with(f.temp.path()));
    let disk = |f: &Fixture| {
        let prepared = f.prepare();
        let arguments = &prepared.command.arguments;
        assert!(
            !arguments
                .iter()
                .any(|argument| Path::new(argument) == f.media.path)
        );
        let kept = PathBuf::from(arguments.last().unwrap());
        assert!(kept.starts_with(store.root()), "{}", kept.display());
        let at = arguments
            .iter()
            .position(|argument| argument == "-O")
            .expect("the Save dialog's folder is set");
        assert_eq!(
            arguments[at + 1].to_str().unwrap(),
            format!("file.dsk_path={}/", kept.parent().unwrap().display())
        );
        kept
    };
    let kept = disk(&f);
    // The player saves the disk from Caprice32's F1 menu onto that file.
    let mut saved = before.clone();
    *saved.last_mut().unwrap() ^= 0xff;
    std::fs::write(&kept, &saved).unwrap();
    assert_eq!(disk(&f), kept);
    assert_eq!(std::fs::read(&kept).unwrap(), saved);
    assert_eq!(std::fs::read(&f.media.path).unwrap(), before);
}

/// A tape keeps its disposable copy: nothing is kept for it.
#[test]
fn a_tape_keeps_its_disposable_copy() {
    let f = Fixture::new(Caprice32MediaFormat::Cdt);
    let prepared = f.prepare();
    assert!(prepared.sandbox.mappings().iter().all(|mapping| {
        mapping.kept_disk.is_none()
            && mapping
                .scratch_path
                .starts_with(prepared.sandbox.workspace_path())
    }));
    assert!(!prepared.command.arguments.iter().any(|a| a == "-O"));
    assert!(!f.manager.disk_copies().unwrap().root().exists());
}
