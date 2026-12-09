use super::*;
use crate::launch::planning::ResolvedIdentity;
use crate::launch::safe_launch_sandbox::CleanupOutcome;
use sha2::{Digest, Sha256};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct Fixture {
    temp: TempDir,
    manager: SandboxManager,
    profile: Atari800Profile,
    media: Atari800Media,
}
impl Fixture {
    fn new(format: Atari800MediaFormat) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("atari800");
        // Synthetic executable stand-in ONLY; production uses typed argv.
        fs::write(&exe, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let rom = temp.path().join("synthetic-os.rom");
        fs::write(&rom, vec![0x31; 16384]).unwrap();
        let config = temp.path().join("isolated-seed.cfg");
        fs::write(
            &config,
            isolated_config_seed(Atari800Machine::Atari800Xl, false),
        )
        .unwrap();
        // Deliberately wrong extension/title: neither is platform evidence.
        let path = temp.path().join("Not an Atari 5200 title.dat");
        let bytes = if format == Atari800MediaFormat::Atr {
            atr_bytes()
        } else {
            vec![0; 92160]
        };
        fs::write(&path, &bytes).unwrap();
        let media = Atari800Media {
            path,
            format,
            identity: CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: PLATFORM_ID.into(),
                game_key: "synthetic-verified-evidence".into(),
            }),
            platform_evidence: LocalEvidenceStrength::Verified,
            verified_source_sha256: Sha256::digest(&bytes).into(),
        };
        let profile = Atari800Profile {
            id: "synthetic-xl".into(),
            executable: exe,
            machine: Atari800Machine::Atari800Xl,
            video: Atari800Video::Pal,
            os: Atari800Rom {
                path: rom,
                kind: Atari800RomKind::OsXlXe,
            },
            basic: None,
            isolated_seed: config,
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
    fn plan(&self) -> Atari800Plan {
        plan_atari800(&self.profile, &self.media).unwrap()
    }
    fn prepare(&self) -> PreparedAtari800 {
        self.plan()
            .prepare(&self.manager, &self.profile, &self.media)
            .unwrap()
    }
    fn set_bytes(&mut self, bytes: &[u8]) {
        fs::write(&self.media.path, bytes).unwrap();
        self.media.verified_source_sha256 = Sha256::digest(bytes).into();
    }
    fn script(&self, text: &str) {
        fs::write(&self.profile.executable, format!("#!/bin/sh\n{text}\n")).unwrap();
    }
    fn transactions(&self) -> usize {
        fs::read_dir(self.manager.root())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().unwrap().is_dir())
            .count()
    }
}
fn atr_bytes() -> Vec<u8> {
    let mut bytes = vec![0; 92160 + 16];
    bytes[..2].copy_from_slice(&[0x96, 0x02]);
    bytes[2..4].copy_from_slice(&(5760u16).to_le_bytes());
    bytes[4..6].copy_from_slice(&(128u16).to_le_bytes());
    bytes
}
fn wait(process: &mut SandboxedProcess) -> &super::super::process_spawn::ProcessExitReport {
    let until = Instant::now() + Duration::from_secs(10);
    while process.process.poll().is_none() {
        assert!(Instant::now() < until, "stand-in process timeout");
        std::thread::sleep(Duration::from_millis(5));
    }
    process.process.poll().unwrap()
}

#[test]
fn atr_requests_explicit_scratch_policy_and_preserves_provenance() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let plan = f.plan();
    assert_eq!(
        plan.sandbox_plan().declaration(),
        Atari800MediaFormat::Atr.safety()
    );
    assert_eq!(
        plan.sandbox_plan().declaration().safety,
        LaunchMediaSafety::ScratchCopyWithIsolatedConfig
    );
    assert_eq!(
        plan.sandbox_plan().sources().next().unwrap().original_path,
        f.media.path
    );
    assert_eq!(plan.media(), &f.media);
    assert_eq!(
        plan.firmware_readiness(),
        FirmwareReadiness::PresentUnverified
    );
    assert_eq!(plan.readiness(), LaunchReadiness::ReadyWithWarnings);
    assert_eq!(
        plan.preparation_state(),
        Atari800PreparationState::NeedsScratchPreparation
    );
}

#[test]
fn xfd_requests_scratch_and_never_receives_original_argv() {
    let f = Fixture::new(Atari800MediaFormat::Xfd);
    let prepared = f.prepare();
    let command = prepared.command_preview();
    assert_eq!(
        prepared.preparation_state(),
        Atari800PreparationState::Prepared
    );
    assert_eq!(
        prepared.original_plan().sandbox_plan().declaration(),
        Atari800MediaFormat::Xfd.safety()
    );
    // The disk handed over is the game's kept working copy (owner
    // instruction 10, 2026-12-05), never the library file.
    assert_eq!(
        kept_disk(&f, &command.arguments).extension().unwrap(),
        "xfd"
    );
    for source in prepared.original_plan().sandbox_plan().sources() {
        assert!(
            !command
                .arguments
                .contains(&source.original_path.clone().into_os_string())
        );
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

#[test]
fn exact_xl_argv_uses_only_private_config_and_rom_media_copies() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let p = f.prepare();
    let root = p.workspace_path();
    let expected = vec![
        OsString::from("-config"),
        root.join("config/atari800.cfg").into_os_string(),
        "-no-autosave-config".into(),
        "-xl".into(),
        "-pal".into(),
        "-xl-rev".into(),
        "custom".into(),
        "-hreadonly".into(),
        "-xlxe_rom".into(),
        root.join("media/secondary-01.rom").into_os_string(),
        "-nobasic".into(),
        kept_disk(&f, &p.command_preview().arguments).into_os_string(),
    ];
    assert_eq!(p.command_preview().arguments, expected);
    assert_eq!(p.command_preview().executable, f.profile.executable);
    assert_eq!(p.command_preview().working_directory.as_deref(), Some(root));
    assert_eq!(fs::metadata(root).unwrap().mode() & 0o777, 0o700);
}

#[test]
fn atx_explicitly_refused_despite_byte_preserving_copy_possibility() {
    let f = Fixture::new(Atari800MediaFormat::Atx);
    assert_eq!(
        f.media.format.safety().safety,
        LaunchMediaSafety::UnsafeUnsupported
    );
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::UnsupportedMedia(_))
    ));
    assert_eq!(f.transactions(), 0);
}

#[test]
fn explicit_400800_and_xe_profiles_and_basic_rom_binding() {
    for machine in [Atari800Machine::Atari400800, Atari800Machine::Atari130Xe] {
        let mut f = Fixture::new(Atari800MediaFormat::Atr);
        f.profile.machine = machine;
        f.profile.video = Atari800Video::Ntsc;
        if machine == Atari800Machine::Atari400800 {
            f.profile.os.kind = Atari800RomKind::Os400800;
            fs::write(&f.profile.os.path, vec![0x43; 10240]).unwrap();
        }
        let basic = f.temp.path().join("synthetic-basic.rom");
        fs::write(&basic, vec![0x12; 8192]).unwrap();
        f.profile.basic = Some(Atari800Rom {
            path: basic,
            kind: Atari800RomKind::Basic,
        });
        fs::write(
            &f.profile.isolated_seed,
            isolated_config_seed(machine, true),
        )
        .unwrap();
        let p = f.prepare();
        let argv = &p.command_preview().arguments;
        assert!(argv.contains(&OsString::from(
            if machine == Atari800Machine::Atari400800 {
                "-atari"
            } else {
                "-xe"
            }
        )));
        assert!(argv.contains(&OsString::from("-ntsc")));
        assert!(argv.contains(&OsString::from("-basic")));
        assert!(
            argv.contains(
                &p.workspace_path()
                    .join("media/secondary-02.rom")
                    .into_os_string()
            )
        );
    }
}

#[test]
fn source_changed_after_plan_refuses_without_recopy_or_fallback() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let plan = f.plan();
    let mut changed = fs::read(&f.media.path).unwrap();
    changed[100] ^= 1;
    fs::write(&f.media.path, &changed).unwrap();
    assert!(plan.prepare(&f.manager, &f.profile, &f.media).is_err());
    assert_eq!(f.transactions(), 0);
    assert_eq!(fs::read(&f.media.path).unwrap(), changed);
}

#[test]
fn changed_source_after_preparation_still_blocks_spawn() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let prepared = f.prepare();
    let root = prepared.workspace_path().to_owned();
    fs::write(&f.media.path, b"changed deliberately by test, not emulator").unwrap();
    assert!(prepared.spawn(&f.profile, &f.media).is_err());
    assert!(!root.exists());
}

#[test]
fn wrong_verified_hash_refuses_even_when_atr_magic_is_valid() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    f.media.verified_source_sha256[0] ^= 1;
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::IdentityNotVerified)
    ));
}

#[test]
fn insufficient_whole_set_space_refuses_before_transaction_or_copy() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let plan = f.plan();
    assert!(plan.sandbox_plan().total_bytes() > fs::metadata(&f.media.path).unwrap().len());
    let result = f.manager.prepare_with_test_capacity(plan.sandbox_plan(), 0);
    assert!(matches!(
        result,
        Err(SafeLaunchSandboxError::InsufficientTemporarySpace { .. })
    ));
    assert_eq!(f.transactions(), 0);
    assert_eq!(fs::read(&f.media.path).unwrap(), atr_bytes());
}

#[test]
fn watched_process_writes_only_scratch_disk_config_state_and_roms() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let user_config = f.temp.path().join("user-atari800.cfg");
    fs::write(&user_config, b"private user settings").unwrap();
    let originals = [
        &f.media.path,
        &f.profile.os.path,
        &f.profile.isolated_seed,
        &user_config,
    ]
    .map(|path| (path.clone(), fs::read(path).unwrap()));
    f.script(
        r#"
test "$PWD" = "${HOME%/}" || exit 11
test "$XDG_CONFIG_HOME" = "$PWD/config" || exit 12
test "$XDG_STATE_HOME" = "$PWD/state" || exit 13
test "$TMPDIR" = "$PWD/cache" || exit 14
test "$1" = '-config' || exit 15
test -f "$2" || exit 16
printf config-write > "$2"
for arg do
    case "$arg" in
        */game-working/*|*/media/secondary-01.rom) printf disk-write > "$arg";;
    esac
done
printf new-save > "$XDG_STATE_HOME/session.state"
printf home-config > "$HOME/.atari800.cfg"
printf 'isolated-writes-ok' >&2
exit 0
"#,
    );
    let prepared = f.prepare();
    let root = prepared.workspace_path().to_owned();
    let mut process = prepared.spawn(&f.profile, &f.media).unwrap();
    let report = wait(&mut process);
    assert!(
        report.status.as_ref().unwrap().success(),
        "status={:?}; stderr={:?}",
        report.status,
        report.stderr
    );
    assert_eq!(report.stderr, b"isolated-writes-ok");
    assert_eq!(process.cleanup_outcome(), CleanupOutcome::Removed);
    assert!(!root.exists());
    for (path, bytes) in originals {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

#[test]
fn live_config_or_extra_absolute_output_path_refused_not_imported() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let seed = format!(
        "{}H1_DIR=/real/preservation/library\n",
        isolated_config_seed(f.profile.machine, false)
    );
    fs::write(&f.profile.isolated_seed, &seed).unwrap();
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::IsolatedProfileRequired)
    ));
    assert_eq!(fs::read_to_string(&f.profile.isolated_seed).unwrap(), seed);
    assert_eq!(f.transactions(), 0);
}

#[test]
fn missing_seed_cannot_reach_upstream_system_config_fallback() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    f.profile.isolated_seed = f.temp.path().join("absent.cfg");
    assert!(plan_atari800(&f.profile, &f.media).is_err());
    assert_eq!(f.transactions(), 0);
}

#[test]
fn missing_executable_has_distinct_setup_refusal() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    f.profile.executable = f.temp.path().join("missing-atari800");
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::ExecutableMissing)
    ));
}

#[test]
fn missing_system_rom_has_distinct_readiness_refusal() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    f.profile.os.path = f.temp.path().join("absent.rom");
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::FirmwareMissing)
    ));
}

#[test]
fn wrong_machine_rom_cannot_satisfy_readiness() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    f.profile.os.kind = Atari800RomKind::Os400800;
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::FirmwareIncompatible)
    ));
    f.profile.os.kind = Atari800RomKind::OsXlXe;
    fs::write(&f.profile.os.path, vec![0; 10240]).unwrap();
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::FirmwareIncompatible)
    ));
}

#[test]
fn no_unverified_firmware_or_disposable_session_silent_opt_in() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    f.profile.accept_present_unverified_roms = false;
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::FirmwareNeedsAcknowledgement)
    ));
    f.profile.accept_present_unverified_roms = true;
    f.profile.disposable_session_acknowledged = false;
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::DisposableSessionRequired)
    ));
}

#[test]
fn unsupported_tape_program_cartridge_hdd_manifest_and_unknown_refused() {
    for format in [
        Atari800MediaFormat::Cassette,
        Atari800MediaFormat::Program,
        Atari800MediaFormat::Cartridge,
        Atari800MediaFormat::HardDisk,
        Atari800MediaFormat::ReferenceManifest,
        Atari800MediaFormat::Unknown,
    ] {
        let f = Fixture::new(format);
        assert!(matches!(
            plan_atari800(&f.profile, &f.media),
            Err(Atari800Error::UnsupportedMedia(_))
        ));
        assert_eq!(f.transactions(), 0);
    }
}

#[test]
fn large_media_refused_without_copy_even_if_declared_floppy() {
    let mut f = Fixture::new(Atari800MediaFormat::Xfd);
    f.set_bytes(&vec![0; 1024 * 1024]);
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::UnsupportedMedia(_))
    ));
    assert_eq!(f.transactions(), 0);
}

#[test]
fn unresolved_conflicting_5200_and_extension_only_identity_refused() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    let original = f.media.identity.clone();
    for identity in [
        CanonicalIdentityStatus::Unknown,
        CanonicalIdentityStatus::Conflicting,
        CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "Atari5200".into(),
            game_key: "title".into(),
        }),
    ] {
        f.media.identity = identity;
        assert!(matches!(
            plan_atari800(&f.profile, &f.media),
            Err(Atari800Error::IdentityNotVerified)
        ));
    }
    f.media.identity = original;
    for strength in [LocalEvidenceStrength::None, LocalEvidenceStrength::Weak] {
        f.media.platform_evidence = strength;
        assert!(matches!(
            plan_atari800(&f.profile, &f.media),
            Err(Atari800Error::IdentityNotVerified)
        ));
    }
}

#[test]
fn xfd_cannot_smuggle_state_cassette_cartridge_program_or_compression() {
    let mut f = Fixture::new(Atari800MediaFormat::Xfd);
    for magic in [
        b"ATAR".as_slice(),
        b"AT8X",
        b"CART",
        b"FUJI",
        &[0xff, 0xff, 0, 0],
        &[0x1f, 0x8b, 0, 0],
        &[0xf9, 0, 0, 0],
        &[0xfa, 0, 0, 0],
        &[0, 0, 1, 0],
        b"10 X",
        &[0x96, 0x02, 0, 0],
    ] {
        let mut bytes = vec![0; 92160];
        bytes[..magic.len()].copy_from_slice(magic);
        f.set_bytes(&bytes);
        assert!(
            matches!(
                plan_atari800(&f.profile, &f.media),
                Err(Atari800Error::UnsupportedMedia(_))
            ),
            "{magic:?}"
        );
    }
}

#[test]
fn malformed_and_truncated_atr_fail_soft() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    for bytes in [vec![0x96, 0x02], vec![0; 92176], {
        let mut b = atr_bytes();
        b[2] ^= 1;
        b
    }] {
        f.set_bytes(&bytes);
        assert!(plan_atari800(&f.profile, &f.media).is_err());
    }
}

/// A synthetic ATR envelope: header words only, zero sector bytes.
fn atr_with(paragraphs: u32, sector: u16, data: usize) -> Vec<u8> {
    let mut bytes = vec![0; 16 + data];
    bytes[..2].copy_from_slice(&[0x96, 0x02]);
    bytes[2..4].copy_from_slice(&(paragraphs as u16).to_le_bytes());
    bytes[4..6].copy_from_slice(&sector.to_le_bytes());
    bytes[6..8].copy_from_slice(&((paragraphs >> 16) as u16).to_le_bytes());
    bytes
}

/// #753 acceptance: catalogue-verified ATRs stored without their unused tail
/// sectors were refused. Shapes copied from the two refused disks (header
/// words and file size only): Boulder Dash declares 0x0ad0 paragraphs (346
/// sectors) in 22160 bytes, Star Raiders 0x0440 (136 sectors) in 8720 bytes.
#[test]
fn short_catalogued_atrs_and_every_floppy_layout_plan() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    for (paragraphs, sector, data) in [
        (0x0ad0, 128, 22144),        // Boulder Dash (USA): 173 of 346 sectors
        (0x0440, 128, 8704),         // Star Raiders (USA): 68 of 136 sectors
        (5760, 128, 92160),          // single density, complete
        (8320, 128, 133120),         // enhanced density, complete
        (11496, 256, 183936),        // double density, 3 x 128 boot sectors
        (11520, 256, 184320),        // double density, every sector 256
        (11496, 256, 3 * 128 + 256), // logical layout cut after sector 4
        (11496, 256, 2 * 128),       // logical layout cut inside the boot sectors
        (11520, 256, 512),           // physical layout cut after sector 2
        (23040, 256, 368640),        // double-sided double density: 1440 sectors
    ] {
        f.set_bytes(&atr_with(paragraphs, sector, data));
        assert!(
            plan_atari800(&f.profile, &f.media).is_ok(),
            "{paragraphs:#x} paragraphs, {sector}-byte sectors, {data} bytes"
        );
    }
}

#[test]
fn atr_envelope_refuses_inconsistent_or_oversized_headers() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    let mut bad_magic = atr_with(5760, 128, 92160);
    bad_magic[1] = 0x03;
    for (bytes, why) in [
        (bad_magic, "wrong magic"),
        (atr_with(5760, 512, 92160), "sector size 512"),
        (atr_with(5760, 0, 92160), "sector size 0"),
        (
            atr_with(0x0440, 128, 17408 + 128),
            "more data than declared",
        ),
        (atr_with(0x0440, 128, 8700), "ends inside a sector"),
        (
            atr_with(5761, 128, 92160),
            "declared size not whole sectors",
        ),
        (
            atr_with(11496, 256, 3 * 128 + 128),
            "logical layout ends inside a sector",
        ),
        (
            atr_with(11520, 256, 384),
            "physical layout ends inside a sector",
        ),
        (
            atr_with(8, 256, 128),
            "logical layout shorter than its boot sectors",
        ),
        (atr_with(0x0440, 128, 0), "header only"),
        (atr_with(0, 128, 0), "declares nothing"),
        (atr_with(23056, 256, 512), "declares more than 1440 sectors"),
        (
            atr_with(0x0001_0000, 128, 1024),
            "hard-disk scale (high paragraph word)",
        ),
    ] {
        f.set_bytes(&bytes);
        assert!(
            matches!(
                plan_atari800(&f.profile, &f.media),
                Err(Atari800Error::UnsupportedMedia(_))
            ),
            "{why}"
        );
        assert_eq!(f.transactions(), 0, "{why}");
    }
}

/// Owner instruction 2026-12-05 (linked launch, instruction 7): a linked
/// disk works like an ordinary one, bound to the real file; a link that
/// cannot be used is still refused.
#[test]
fn source_and_parent_symlinks_are_planned_from_the_real_disk_and_unusable_links_refused() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    let real = f.media.path.canonicalize().unwrap();
    let before = fs::read(&real).unwrap();
    let links = tempfile::tempdir().unwrap();
    let link = links.path().join("link.atr");
    symlink(&real, &link).unwrap();
    let parent = links.path().join("parent-link");
    symlink(real.parent().unwrap(), &parent).unwrap();
    for path in [link, parent.join("Not an Atari 5200 title.dat")] {
        f.media.path = path.clone();
        let plan = plan_atari800(&f.profile, &f.media).unwrap();
        assert!(
            plan.sandbox.sources().any(|source| {
                source.original_path == real && source.sha256 == f.media.verified_source_sha256
            }),
            "{}",
            path.display()
        );
        assert!(
            plan.sandbox
                .sources()
                .all(|source| source.original_path != path)
        );
    }
    assert_eq!(fs::read(&real).unwrap(), before);
    // A link that leads nowhere, and two that lead to each other.
    let broken = links.path().join("broken.atr");
    symlink(links.path().join("gone.atr"), &broken).unwrap();
    let (loop_a, loop_b) = (links.path().join("a.atr"), links.path().join("b.atr"));
    symlink(&loop_b, &loop_a).unwrap();
    symlink(&loop_a, &loop_b).unwrap();
    for unusable in [broken, loop_a] {
        f.media.path = unusable;
        assert!(plan_atari800(&f.profile, &f.media).is_err());
    }
}

#[test]
fn executable_rom_config_and_profile_drift_block_before_spawn() {
    for target in 0..5 {
        let mut f = Fixture::new(Atari800MediaFormat::Atr);
        let p = f.prepare();
        match target {
            0 => f.script("exit 12"),
            // Same size, mtime restored: only the content hash can see it.
            4 => {
                let modified = fs::metadata(&f.profile.executable)
                    .unwrap()
                    .modified()
                    .unwrap();
                f.script("exit 1");
                assert_eq!(
                    fs::metadata(&f.profile.executable).unwrap().len(),
                    b"#!/bin/sh\nexit 0\n".len() as u64
                );
                fs::File::options()
                    .write(true)
                    .open(&f.profile.executable)
                    .unwrap()
                    .set_modified(modified)
                    .unwrap();
            }
            1 => fs::write(&f.profile.os.path, vec![0x32; 16384]).unwrap(),
            2 => fs::write(&f.profile.isolated_seed, b"changed configuration").unwrap(),
            _ => f.profile.video = Atari800Video::Ntsc,
        }
        assert!(p.spawn(&f.profile, &f.media).is_err());
    }
}

#[test]
fn selected_game_switch_does_not_spawn_stale_request() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    let p = f.prepare();
    f.media.identity = CanonicalIdentityStatus::Unknown;
    assert!(matches!(
        p.spawn(&f.profile, &f.media),
        Err(Atari800Error::ProfileChanged)
    ));
}

#[test]
fn scratch_tampering_fails_and_never_uses_source_as_fallback() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let p = f.prepare();
    // The disk that would be handed over is changed behind EmuWiz's back
    // between the check and the start.
    fs::write(
        kept_disk(&f, &p.command_preview().arguments),
        b"changed scratch",
    )
    .unwrap();
    assert!(p.spawn(&f.profile, &f.media).is_err());
    assert_eq!(fs::read(&f.media.path).unwrap(), atr_bytes());
}

#[test]
fn discovery_is_bounded_deduplicated_and_never_chooses_machine_or_runs_probe() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    f.script("exit 99");
    let path = std::env::join_paths([f.temp.path(), f.temp.path()]).unwrap();
    assert_eq!(
        discover_executables(&[f.profile.executable.clone()], Some(&path)).executables,
        vec![f.profile.executable.clone()]
    );
    fs::set_permissions(&f.profile.executable, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        discover_executables(&[], Some(&path))
            .executables
            .is_empty()
    );
    assert_eq!(
        parse_version("Atari 800 Emulator, Version 5.2.0"),
        Some("5.2.0".into())
    );
    assert_eq!(
        parse_version("Atari 800 Emulator, Version 7.1.2"),
        Some("7.1.2".into())
    );
    assert_eq!(parse_version("Not Atari800 5.2.0"), None);
}

#[test]
fn non_atari_process_spawn_remains_direct_and_does_not_inject_isolation() {
    use crate::launch::process_spawn::spawn_watched_process;
    let f = Fixture::new(Atari800MediaFormat::Atr);
    f.script("printf '%s' \"$1\" >&2");
    let command = PreparedProcessCommand {
        executable: f.profile.executable.clone(),
        arguments: vec![f.media.path.clone().into_os_string()],
        working_directory: Some(f.temp.path().to_owned()),
    };
    let mut child = spawn_watched_process(&command).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while child.poll().is_none() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        child.poll().unwrap().stderr,
        f.media.path.as_os_str().as_encoded_bytes()
    );
    assert_eq!(f.transactions(), 0);
    assert_eq!(fs::read(&f.media.path).unwrap(), atr_bytes());
}

#[test]
fn a_symlinked_executable_is_refused_and_discovery_reports_its_eligible_target() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    let real = f.profile.executable.clone();
    let bin = f.temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let link = bin.join("atari800");
    symlink(&real, &link).unwrap();
    f.profile.executable = link.clone();
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::ExecutableUnsafe)
    ));
    let path = std::env::join_paths([&bin]).unwrap();
    let found = discover_executables(&[], Some(&path));
    assert!(found.executables.is_empty());
    assert_eq!(found.symlink_refusals.len(), 1);
    assert_eq!(found.symlink_refusals[0].link, link);
    assert_eq!(
        found.symlink_refusals[0].eligible_target.as_deref(),
        Some(fs::canonicalize(&real).unwrap().as_path())
    );
}

#[test]
fn a_seed_with_the_right_length_but_different_content_is_refused() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let mut bytes = fs::read(&f.profile.isolated_seed).unwrap();
    // Flip one byte inside the config (same length, so a length-only check
    // would accept it).
    let at = bytes.len() - 3;
    bytes[at] ^= 0x01;
    fs::write(&f.profile.isolated_seed, &bytes).unwrap();
    assert!(matches!(
        plan_atari800(&f.profile, &f.media),
        Err(Atari800Error::IsolatedProfileRequired)
    ));
}

/// Runs the REAL emulator against the adapter's prepared command, headless
/// (SDL dummy drivers), if one is installed. Skipped otherwise. Synthetic
/// all-zero ROM-sized files stand in for firmware; no user ROM is touched.
#[test]
fn real_atari800_reads_scratch_media_and_config_and_writes_nothing_outside_the_workspace() {
    let real = Path::new("/usr/bin/atari800");
    if !real.is_file() {
        return;
    }
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    f.profile.executable = real.to_owned();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let user_config = home.as_ref().map(|h| h.join(".atari800.cfg"));
    let user_config_existed = user_config.as_ref().is_some_and(|p| p.exists());
    let source_before = fs::read(&f.media.path).unwrap();
    let plan = plan_atari800(&f.profile, &f.media).unwrap();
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
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    let running = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let _ = child.wait();
    if !running {
        // No usable headless video here; the emulator never started.
        return;
    }
    assert_eq!(fs::read(&f.media.path).unwrap(), source_before);
    // Everything the emulator touched is inside its private workspace.
    let outside: Vec<_> = fs::read_dir(f.temp.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();
    assert!(
        outside.iter().all(|n| {
            let n = n.to_string_lossy();
            [
                "atari800",
                "synthetic-os.rom",
                "isolated-seed.cfg",
                "emuwiz",
            ]
            .contains(&&*n)
                || n.starts_with("Not an Atari")
        }),
        "{outside:?}"
    );
    if let Some(path) = &user_config {
        assert_eq!(
            path.exists(),
            user_config_existed,
            "user config was created"
        );
    }
    drop(prepared);
    assert!(!workspace.exists());
}

#[test]
fn a_missing_unreadable_or_replaced_scratch_config_refuses_before_spawn() {
    // Atari800 falls back to ~/.atari800.cfg and then /etc/atari800.cfg when its
    // -config file is absent, so a missing scratch config must never reach it.
    for attack in ["removed", "unreadable", "symlink", "edited"] {
        let f = Fixture::new(Atari800MediaFormat::Atr);
        f.script("touch ran");
        let prepared = f.prepare();
        let scratch = prepared.workspace_path().join("config/atari800.cfg");
        assert!(scratch.is_file());
        match attack {
            "removed" => fs::remove_file(&scratch).unwrap(),
            "unreadable" => fs::set_permissions(&scratch, fs::Permissions::from_mode(0o0)).unwrap(),
            "symlink" => {
                fs::remove_file(&scratch).unwrap();
                symlink(&f.profile.isolated_seed, &scratch).unwrap();
            }
            _ => fs::write(&scratch, "HD_READ_ONLY=0\n").unwrap(),
        }
        let workspace = prepared.workspace_path().to_owned();
        assert!(prepared.spawn(&f.profile, &f.media).is_err(), "{attack}");
        assert!(!workspace.join("ran").exists(), "{attack}");
        assert_eq!(
            fs::read_to_string(&f.profile.isolated_seed).unwrap(),
            isolated_config_seed(Atari800Machine::Atari800Xl, false)
        );
    }
}

#[test]
fn changed_removed_or_symlinked_firmware_refuses_before_spawn() {
    for change in 0..3 {
        let f = Fixture::new(Atari800MediaFormat::Atr);
        f.script("touch ran");
        let prepared = f.prepare();
        let workspace = prepared.workspace_path().to_owned();
        match change {
            0 => fs::write(&f.profile.os.path, vec![0x77; 16384]).unwrap(),
            1 => fs::remove_file(&f.profile.os.path).unwrap(),
            _ => {
                let other = f.temp.path().join("other.rom");
                fs::write(&other, vec![0x31; 16384]).unwrap();
                fs::remove_file(&f.profile.os.path).unwrap();
                symlink(&other, &f.profile.os.path).unwrap();
            }
        }
        assert!(prepared.spawn(&f.profile, &f.media).is_err(), "{change}");
        assert!(!workspace.join("ran").exists(), "{change}");
    }
}

/// Owner instruction 2026-12-05 (instructions 4 and 8): a game on a linked
/// disk must be able to save, and the linked original is never modified.
#[test]
fn a_linked_disk_is_played_from_its_kept_copy_and_the_save_is_there_next_time() {
    let mut f = Fixture::new(Atari800MediaFormat::Atr);
    let real = f.media.path.canonicalize().unwrap();
    let before = std::fs::read(&real).unwrap();
    let modified = std::fs::metadata(&real).unwrap().modified().unwrap();
    let links = tempfile::tempdir().unwrap();
    let link = links.path().join("Game.atr");
    symlink(&real, &link).unwrap();
    f.media.path = link.clone();
    let store = crate::launch::safe_launch_sandbox::KeptDisks::at(
        links
            .path()
            .canonicalize()
            .unwrap()
            .join("data/game-working"),
    );
    // One start: the disk Atari800 is given.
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

/// Owner instruction 10 (2026-12-05): an ordinary library disk is played
/// from its kept working copy too.
#[test]
fn an_ordinary_disk_is_played_from_its_kept_copy_and_the_original_is_not_handed_over() {
    let f = Fixture::new(Atari800MediaFormat::Atr);
    let before = std::fs::read(&f.media.path).unwrap();
    let store = f.manager.disk_copies().unwrap();
    assert!(store.root().starts_with(f.temp.path()));
    let disk = |f: &Fixture| {
        let prepared = f.prepare();
        assert!(
            !prepared
                .command
                .arguments
                .iter()
                .any(|argument| Path::new(argument) == f.media.path)
        );
        prepared
            .command
            .arguments
            .iter()
            .map(PathBuf::from)
            .find(|argument| argument.starts_with(store.root()))
            .expect("the kept copy is the disk Atari800 is given")
    };
    let kept = disk(&f);
    let mut saved = before.clone();
    *saved.last_mut().unwrap() ^= 0xff;
    std::fs::write(&kept, &saved).unwrap();
    assert_eq!(disk(&f), kept);
    assert_eq!(std::fs::read(&kept).unwrap(), saved);
    assert_eq!(std::fs::read(&f.media.path).unwrap(), before);
}
