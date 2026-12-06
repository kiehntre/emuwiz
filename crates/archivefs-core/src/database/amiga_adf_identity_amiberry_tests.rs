//! A DAT-verified ADF -> Amiberry ADF offer -> click-time recheck -> private
//! sandbox -> a stand-in `amiberry` that records exactly what it was given.
//! Synthetic disks and catalogue; nothing touches a real library, profile or
//! emulator. One test runs a real Amiberry binary, only when
//! `EMUWIZ_REAL_AMIBERRY` names one (disposable fixtures; run it with
//! `/dev/input` hidden and a scratch HOME).
use super::*;
use crate::launch::amiberry_adf::{
    AMIBERRY_DRIVE0_FLAG, AMIBERRY_NO_GUI_FLAG, AmiberryAdfLaunchRequest, AmiberryAdfRefusal,
    build_amiberry_adf_request, build_unverified_amiberry_adf_request,
    launch_amiberry_adf_identified, launch_amiberry_adf_with, launch_for_key, unverified_adf_key,
};
use crate::launch::amiga_display::{AmigaBorders, AmigaDisplaySettings, AmigaScaling};
use crate::launch::safe_launch_sandbox::{SandboxManager, SandboxedProcess};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

struct Amiberry {
    roots: AmigaProfileDiscoveryRoots,
    executable: PathBuf,
    profile: PathBuf,
    log: PathBuf,
    sandbox: tempfile::TempDir,
}

/// Drive 0 holds the game's kept working disk (owner instructions 8 and 10,
/// 2026-12-05): inside this test's own store, under a name EmuWiz made.
fn assert_kept_disk(emu: &Amiberry, disk: &str) {
    let disk = Path::new(disk);
    assert!(
        disk.starts_with(emu.sandbox.path().join("emuwiz/game-working")),
        "{}",
        disk.display()
    );
    assert!(disk.ends_with("disk.adf"), "{}", disk.display());
}

/// A stand-in that logs its argv, HOME and scratch config, then writes into
/// the disk it was handed (as a game saving would).
fn stand_in(log: &Path) -> String {
    format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{log}'\nprintf 'HOME=%s\\n' \"$HOME\" >> '{log}'\ncat \"$2\" > '{log}.config'\nprintf 'saved' >> \"$4\"\nexit 0\n",
        log = log.display()
    )
}

fn amiberry(lab: &Lab, profile_body: &str, script: Option<String>) -> Amiberry {
    let base = lab.root.join("amiberry-emu");
    let config_root = base.join("amiberry-config");
    fs::create_dir_all(config_root.join("configs")).unwrap();
    let executable = base.join("bin").join("amiberry");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    let log = base.join("launch.log");
    fs::write(&executable, script.unwrap_or_else(|| stand_in(&log))).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let profile = config_root.join("configs").join("A500.uae");
    fs::write(&profile, profile_body).unwrap();
    Amiberry {
        roots: AmigaProfileDiscoveryRoots {
            home: base.join("home"),
            xdg_config_home: base.join("xdg-config"),
            xdg_data_home: base.join("xdg-data"),
            explicit_configuration_roots: vec![(AmigaEmulatorKind::Amiberry, config_root)],
            portable_configuration_roots: Vec::new(),
            explicit_executables: vec![(AmigaEmulatorKind::Amiberry, executable.clone())],
            known_version_outputs: Default::default(),
        },
        executable,
        profile,
        log,
        sandbox: tempfile::tempdir().unwrap(),
    }
}

fn kickstart(lab: &Lab) -> PathBuf {
    let rom = lab.root.join("kick13.rom");
    fs::write(&rom, b"user-supplied kickstart stand-in").unwrap();
    rom
}

fn plain(lab: &Lab) -> String {
    format!(
        "chipset_compatible=A500\nkickstart_rom_file={}\n",
        kickstart(lab).display()
    )
}

fn offer(
    lab: &Lab,
    emu: &Amiberry,
) -> std::result::Result<AmiberryAdfLaunchRequest, AmiberryAdfRefusal> {
    let identity = lab.identity("amiga", "speedball.adf").expect("verified");
    offer_blind(lab, emu, &identity)
}

/// [`offer`] for a given identity decision.
fn offer_blind(
    lab: &Lab,
    emu: &Amiberry,
    identity: &crate::dat::amiga_adf_identity::AmigaAdfLaunchIdentity,
) -> std::result::Result<AmiberryAdfLaunchRequest, AmiberryAdfRefusal> {
    let profile = crate::patch_manager::discover_amiga_profiles(&emu.roots)
        .profiles
        .into_iter()
        .find(|p| p.emulator == AmigaEmulatorKind::Amiberry && p.eligible)
        .expect("Amiberry installation");
    build_amiberry_adf_request(
        identity,
        &lab.path("amiga", "speedball.adf"),
        &profile,
        &emu.roots,
        lab.root.join("library.sqlite3"),
        lab.root.join("unused.toml"),
    )
}

fn click(
    lab: &Lab,
    emu: &Amiberry,
    request: &AmiberryAdfLaunchRequest,
) -> std::result::Result<crate::launch::amiberry_adf::LaunchedAmiberryAdf, AmiberryAdfRefusal> {
    click_with(lab, emu, request, &AmigaDisplaySettings::default())
}

fn click_with(
    lab: &Lab,
    emu: &Amiberry,
    request: &AmiberryAdfLaunchRequest,
    display: &AmigaDisplaySettings,
) -> std::result::Result<crate::launch::amiberry_adf::LaunchedAmiberryAdf, AmiberryAdfRefusal> {
    launch_amiberry_adf_with(request, &lab.db, &lab.catalogues, display, || {
        SandboxManager::open(emu.sandbox.path())
    })
}

/// Every display choice set, as the Settings control can save them.
fn every_display_choice() -> AmigaDisplaySettings {
    AmigaDisplaySettings {
        aspect_correction: Some(false),
        scaling: Some(AmigaScaling::WholeMultiples),
        borders: Some(AmigaBorders::TvStandard),
        fullscreen: Some(false),
    }
}

fn wait(process: &mut SandboxedProcess, limit: Duration) {
    let until = Instant::now() + limit;
    while process.process.poll().is_none() {
        assert!(Instant::now() < until, "Amiberry did not exit in time");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_verified_adf_plays_a_private_copy_with_a_scratch_config_and_isolated_home() {
    let lab = single();
    let emu = amiberry(&lab, &plain(&lab), None);
    let original = lab.path("amiga", "speedball.adf");
    let disk_before = fs::read(&original).unwrap();
    let profile_before = fs::read(&emu.profile).unwrap();
    let request = offer(&lab, &emu).expect("offered");
    assert_eq!(request.reviewed.request.profile, emu.profile);

    let mut launched = click_with(&lab, &emu, &request, &every_display_choice()).expect("launched");
    wait(&mut launched.process, Duration::from_secs(10));
    let workspace = launched.workspace.clone();
    let log = fs::read_to_string(&emu.log).unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(
        lines[..3],
        [
            "--config",
            workspace.join("config/amiberry.uae").to_str().unwrap(),
            AMIBERRY_DRIVE0_FLAG,
        ]
    );
    assert_kept_disk(&emu, lines[3]);
    assert_eq!(lines[4], AMIBERRY_NO_GUI_FLAG);
    let home = lines[5].strip_prefix("HOME=").expect("HOME logged");
    assert_eq!(Path::new(home), workspace.as_path());
    let config = fs::read_to_string(emu.log.with_extension("log.config")).unwrap();
    assert!(config.contains("chipset_compatible=A500\n"));
    for (key, value) in every_display_choice().amiberry_settings() {
        let line = format!("{key}={value}");
        assert!(config.lines().any(|l| l == line), "{line}");
    }
    assert!(config.contains("floppy0wp=false\n"));
    assert!(!config.contains(original.to_str().unwrap()));
    // The stand-in wrote into its disk; the original and profile are untouched.
    assert_eq!(fs::read(&original).unwrap(), disk_before);
    assert_eq!(fs::read(&emu.profile).unwrap(), profile_before);
}

#[test]
fn an_unverified_or_reidentified_adf_is_refused_at_click_time() {
    let lab = single();
    let emu = amiberry(&lab, &plain(&lab), None);
    let request = offer(&lab, &emu).unwrap();
    let mut stale = lab.catalogues.clone();
    stale.clear();
    assert!(matches!(
        launch_amiberry_adf_with(
            &request,
            &lab.db,
            &stale,
            &AmigaDisplaySettings::default(),
            || SandboxManager::open(emu.sandbox.path())
        ),
        Err(AmiberryAdfRefusal::Identity(R::CatalogueStale))
    ));
    let mut other = request.clone();
    other.reviewed.request.identity_evidence = "adf-sha1:other".into();
    assert!(matches!(
        click(&lab, &emu, &other),
        Err(AmiberryAdfRefusal::IdentityChanged)
    ));
    assert!(!emu.log.exists(), "nothing may start");
}

/// #753 acceptance (owner): an ADF with no catalogue identity can be started
/// in Amiberry after the person confirms the system ("Try anyway"). It is
/// bound to its own bytes by an `unverified:` key, re-derived at the click,
/// never read from or written to the catalogue, and gets the same private
/// copy and scratch configuration, display choices included.
#[test]
fn an_unidentified_adf_tried_anyway_plays_a_private_copy_with_the_display_choices() {
    let lab = lab_in(
        APPLICATIONS,
        &[(
            "Speedball (1988)(Image Works)",
            &[("Speedball (1988)(Image Works).adf", "SPEEDBALL")],
        )],
        &[("amiga", "speedball.adf", "SPEEDBALL")],
    );
    assert!(
        lab.identity("amiga", "speedball.adf").is_err(),
        "no catalogue identity"
    );
    let emu = amiberry(&lab, &plain(&lab), None);
    let original = lab.path("amiga", "speedball.adf");
    let disk_before = fs::read(&original).unwrap();
    let profile = crate::patch_manager::discover_amiga_profiles(&emu.roots)
        .profiles
        .into_iter()
        .find(|p| p.emulator == AmigaEmulatorKind::Amiberry && p.eligible)
        .expect("Amiberry installation");
    let lane = crate::launch::unverified_media::platform_media_identity_fresh(&original, "Amiga")
        .expect("the unverified lane's key");
    let request =
        build_unverified_amiberry_adf_request(&original, &lane.game_key, &profile, &emu.roots)
            .expect("offered");
    assert_eq!(request.reviewed.request.identity_evidence, lane.game_key);
    assert!(request.unverified);
    let key = &request.reviewed.request.identity_evidence;
    assert!(
        crate::launch::unverified_media::is_unverified_key(key),
        "{key}"
    );
    // The catalogue is not consulted: an empty one changes nothing.
    let mut empty = lab.catalogues.clone();
    empty.clear();
    let mut launched =
        launch_amiberry_adf_with(&request, &lab.db, &empty, &every_display_choice(), || {
            SandboxManager::open(emu.sandbox.path())
        })
        .expect("launched");
    wait(&mut launched.process, Duration::from_secs(10));
    let log = fs::read_to_string(&emu.log).unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines[2], AMIBERRY_DRIVE0_FLAG);
    assert_kept_disk(&emu, lines[3]);
    let config = fs::read_to_string(emu.log.with_extension("log.config")).unwrap();
    for (key, value) in every_display_choice().amiberry_settings() {
        let line = format!("{key}={value}");
        assert!(config.lines().any(|l| l == line), "{line}");
    }
    assert!(config.contains("floppy0wp=false\n"));
    assert_eq!(fs::read(&original).unwrap(), disk_before);
    // Still no catalogue identity afterwards: nothing was recorded.
    assert!(lab.identity("amiga", "speedball.adf").is_err());
}

#[test]
fn a_tried_anyway_adf_that_changed_or_poses_as_verified_is_refused() {
    let lab = lab_in(
        APPLICATIONS,
        &[(
            "Speedball (1988)(Image Works)",
            &[("Speedball (1988)(Image Works).adf", "SPEEDBALL")],
        )],
        &[("amiga", "speedball.adf", "SPEEDBALL")],
    );
    let emu = amiberry(&lab, &plain(&lab), None);
    let original = lab.path("amiga", "speedball.adf");
    let profile = crate::patch_manager::discover_amiga_profiles(&emu.roots)
        .profiles
        .into_iter()
        .find(|p| p.emulator == AmigaEmulatorKind::Amiberry && p.eligible)
        .expect("Amiberry installation");
    let lane =
        crate::launch::unverified_media::platform_media_identity_fresh(&original, "Amiga").unwrap();
    let request =
        build_unverified_amiberry_adf_request(&original, &lane.game_key, &profile, &emu.roots)
            .unwrap();
    // An offer for a key the disk does not have is never built.
    assert!(matches!(
        build_unverified_amiberry_adf_request(
            &original,
            "unverified:other:0",
            &profile,
            &emu.roots
        ),
        Err(AmiberryAdfRefusal::Changed)
    ));
    let launch = |request: &AmiberryAdfLaunchRequest| {
        launch_for_key(
            request,
            &unverified_adf_key,
            &AmigaDisplaySettings::default(),
            || SandboxManager::open(emu.sandbox.path()),
        )
    };
    // A "Try anyway" offer cannot carry a catalogue-style key...
    let mut posing = request.clone();
    posing.reviewed.request.identity_evidence = "adf-sha1:0123".into();
    assert!(matches!(launch(&posing), Err(AmiberryAdfRefusal::Changed)));
    // ...nor a verified offer an `unverified:` one.
    let mut flipped = request.clone();
    flipped.unverified = false;
    assert!(matches!(
        launch_amiberry_adf_with(
            &flipped,
            &lab.db,
            &lab.catalogues,
            &AmigaDisplaySettings::default(),
            || SandboxManager::open(emu.sandbox.path())
        ),
        Err(AmiberryAdfRefusal::Changed)
    ));
    // Different bytes after the offer: refused before anything starts.
    fs::write(&original, adf("OTHERDISK")).unwrap();
    assert!(matches!(launch(&request), Err(AmiberryAdfRefusal::Changed)));
    assert!(!emu.log.exists(), "nothing may start");
}

#[test]
fn a_tried_anyway_disk_that_may_belong_to_a_set_is_refused_with_the_reason() {
    let lab = lab_in(
        APPLICATIONS,
        &[],
        &[
            ("amiga", "Lemmings (Disk 1 of 2).adf", "LEMMINGS1"),
            ("amiga", "Lemmings (Disk 2 of 2).adf", "LEMMINGS2"),
        ],
    );
    let emu = amiberry(&lab, &plain(&lab), None);
    let disk = lab.path("amiga", "Lemmings (Disk 1 of 2).adf");
    let lane =
        crate::launch::unverified_media::platform_media_identity_fresh(&disk, "Amiga").unwrap();
    let profile = crate::patch_manager::discover_amiga_profiles(&emu.roots)
        .profiles
        .into_iter()
        .find(|p| p.emulator == AmigaEmulatorKind::Amiberry && p.eligible)
        .unwrap();
    match build_unverified_amiberry_adf_request(&disk, &lane.game_key, &profile, &emu.roots) {
        Err(AmiberryAdfRefusal::NotSingleFloppy(reason)) => {
            assert!(reason.contains("multi-disk"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_unproven_disk_never_gets_an_amiberry_offer() {
    let lab = lab_in(
        APPLICATIONS,
        &[(
            "Speedball (1988)(Image Works)",
            &[("Speedball (1988)(Image Works).adf", "SPEEDBALL")],
        )],
        &[("amiga", "speedball.adf", "SPEEDBALL")],
    );
    assert!(lab.identity("amiga", "speedball.adf").is_err());
}

#[test]
fn a_changed_disk_executable_or_profile_after_the_offer_is_refused() {
    let lab = single();
    let emu = amiberry(&lab, &plain(&lab), None);
    let request = offer(&lab, &emu).unwrap();

    fs::write(&emu.executable, stand_in(&emu.log) + "# replaced\n").unwrap();
    assert!(matches!(
        click(&lab, &emu, &request),
        Err(AmiberryAdfRefusal::Changed)
    ));

    let emu = amiberry(&lab, &plain(&lab), None);
    let request = offer(&lab, &emu).unwrap();
    let other = lab.root.join("other.adf");
    fs::write(&other, adf("OTHER")).unwrap();
    fs::write(
        &emu.profile,
        format!("{}floppy1={}\n", plain(&lab), other.display()),
    )
    .unwrap();
    assert!(matches!(
        click(&lab, &emu, &request),
        Err(AmiberryAdfRefusal::OtherMedia(_))
    ));

    let emu = amiberry(&lab, &plain(&lab), None);
    let request = offer(&lab, &emu).unwrap();
    let original = lab.path("amiga", "speedball.adf");
    let mut bytes = fs::read(&original).unwrap();
    bytes[100] ^= 1;
    fs::write(&original, bytes).unwrap();
    assert!(click(&lab, &emu, &request).is_err());
    assert!(!emu.log.exists(), "nothing may start");
}

/// Rewrites the disk in place with other bytes of the same size and puts
/// its modification time back (as `cp -p` would). Returns the new bytes.
fn swap_in_place(original: &Path) -> Vec<u8> {
    let modified = fs::metadata(original).unwrap().modified().unwrap();
    let mut bytes = fs::read(original).unwrap();
    bytes[100] ^= 1;
    fs::write(original, &bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(original)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(fs::metadata(original).unwrap().len(), bytes.len() as u64);
    bytes
}

/// The saved DAT evidence records the audited file's inode and change time,
/// so an ordinary same-size rewrite with the time put back is refused
/// before any offer.
#[test]
fn a_same_size_same_time_rewrite_is_refused_by_the_saved_evidence() {
    let lab = single();
    let emu = amiberry(&lab, &plain(&lab), None);
    let original = lab.path("amiga", "speedball.adf");
    let bytes = swap_in_place(&original);
    assert!(lab.identity("amiga", "speedball.adf").is_err());
    assert!(!emu.log.exists(), "nothing may start");
    assert_eq!(fs::read(&original).unwrap(), bytes, "the disk is untouched");
}

/// Where the saved evidence cannot see a swap (a filesystem that
/// synthesizes ctime from mtime), its earlier answer still stands; the
/// digest of the private copy Amiberry would run is what refuses it.
#[test]
fn a_swap_the_saved_evidence_cannot_see_is_refused_by_the_launched_copys_digest() {
    let lab = single();
    let emu = amiberry(&lab, &plain(&lab), None);
    let original = lab.path("amiga", "speedball.adf");
    let request = offer(&lab, &emu).unwrap();
    // What the saved evidence says while the disk is still the catalogued one.
    let saved = lab.identity("amiga", "speedball.adf").unwrap();
    let blind = |_: &Path| -> std::result::Result<_, AmiberryAdfRefusal> { Ok(saved.clone()) };
    // With the disk unchanged, the blind decision launches: the seam itself
    // refuses nothing.
    let mut launched =
        launch_amiberry_adf_identified(&request, &blind, &AmigaDisplaySettings::default(), || {
            SandboxManager::open(emu.sandbox.path())
        })
        .expect("launched");
    wait(&mut launched.process, Duration::from_secs(10));
    fs::remove_file(&emu.log).unwrap();

    let bytes = swap_in_place(&original);
    // The offer binds the file as it is now, so only the bytes differ.
    let request = offer_blind(&lab, &emu, &saved).expect("offered");
    assert_eq!(
        launch_amiberry_adf_identified(&request, &blind, &AmigaDisplaySettings::default(), || {
            SandboxManager::open(emu.sandbox.path())
        },)
        .err(),
        Some(AmiberryAdfRefusal::ContentMismatch)
    );
    assert!(!emu.log.exists(), "nothing may start");
    assert_eq!(fs::read(&original).unwrap(), bytes, "the disk is untouched");
}

#[test]
fn missing_kickstart_or_other_media_in_the_profile_blocks_the_offer() {
    let lab = single();
    let emu = amiberry(&lab, "chipset_compatible=A500\n", None);
    assert_eq!(
        offer(&lab, &emu).unwrap_err(),
        AmiberryAdfRefusal::KickstartNotReady(
            crate::patch_manager::AmigaKickstartState::NotConfigured
        )
    );
    let other = lab.root.join("other.adf");
    fs::write(&other, adf("OTHER")).unwrap();
    let emu = amiberry(
        &lab,
        &format!("{}floppy0={}\n", plain(&lab), other.display()),
        None,
    );
    assert!(matches!(
        offer(&lab, &emu),
        Err(AmiberryAdfRefusal::OtherMedia(_))
    ));
}

/// Real Amiberry, gated: `EMUWIZ_REAL_AMIBERRY=/path/to/amiberry` (and, for
/// an unpacked build, `EMUWIZ_REAL_AMIBERRY_LIBS` plus headless SDL drivers). A wrapper
/// named `amiberry` bounds the run (the emulator does not exit by itself)
/// and keeps its output; the real binary receives the route's exact argv and
/// environment. Proves the disk and profile stay unchanged and that Amiberry
/// loaded the scratch config with the private disk in drive 0.
#[test]
fn real_amiberry_runs_the_private_session_without_touching_originals() {
    let Some(real) = std::env::var_os("EMUWIZ_REAL_AMIBERRY") else {
        return;
    };
    let lab = single();
    let output = lab.root.join("amiberry-real.log");
    // The launch environment is the sandbox's own (the test harness also
    // drops LD_LIBRARY_PATH); carry over only what this run names for an
    // unpacked binary: its library folder and headless SDL drivers.
    let carried: String = [
        ("EMUWIZ_REAL_AMIBERRY_LIBS", "LD_LIBRARY_PATH"),
        ("SDL_VIDEODRIVER", "SDL_VIDEODRIVER"),
        ("SDL_AUDIODRIVER", "SDL_AUDIODRIVER"),
    ]
    .iter()
    .filter_map(|(from, to)| {
        std::env::var(from)
            .ok()
            .map(|value| format!("export {to}='{value}'\n"))
    })
    .collect();
    let wrapper = format!(
        "#!/bin/sh\n{carried}exec timeout -k 2 8 '{}' --log \"$@\" > '{}' 2>&1\n",
        Path::new(&real).display(),
        output.display()
    );
    let emu = amiberry(&lab, &plain(&lab), Some(wrapper));
    let original = lab.path("amiga", "speedball.adf");
    let disk_before = fs::read(&original).unwrap();
    let profile_before = fs::read(&emu.profile).unwrap();
    let request = offer(&lab, &emu).unwrap();
    let mut launched = click_with(&lab, &emu, &request, &every_display_choice()).expect("launched");
    wait(&mut launched.process, Duration::from_secs(20));
    let log = fs::read_to_string(&output).unwrap();
    let workspace = launched.workspace.display().to_string();
    assert!(
        log.contains(&format!("loading file {workspace}/config/amiberry.uae")),
        "scratch config not loaded"
    );
    assert!(
        log.contains("game-working"),
        "the game's kept working disk is not in drive 0"
    );
    assert!(!log.contains(original.to_str().unwrap()));
    assert_eq!(fs::read(&original).unwrap(), disk_before);
    assert_eq!(fs::read(&emu.profile).unwrap(), profile_before);
}

/// Installs build `build` of Amiberry's Flatpak under the Flatpak folder of
/// `data`, laid out as Flatpak lays it out (`current` and `active` are
/// links), replacing whichever build was current.
fn deploy_amiberry_flatpak(data: &Path, build: &str) {
    use crate::launch::amiberry_adf::AMIBERRY_FLATPAK_APP_ID;
    let app = data.join("flatpak/app").join(AMIBERRY_FLATPAK_APP_ID);
    let builds = app.join("x86_64/stable");
    fs::create_dir_all(builds.join(build)).unwrap();
    fs::write(builds.join(build).join("metadata"), "[Application]\n").unwrap();
    let _ = fs::remove_file(app.join("current"));
    std::os::unix::fs::symlink("x86_64/stable", app.join("current")).unwrap();
    let _ = fs::remove_file(builds.join("active"));
    std::os::unix::fs::symlink(build, builds.join("active")).unwrap();
}

/// A stand-in `flatpak` that logs its argv, HOME and FLATPAK_USER_DIR, then
/// writes into the disk named after `-0` (as a game saving would).
fn flatpak_stand_in(log: &Path) -> String {
    format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{log}'\nprintf 'HOME=%s\\n' \"$HOME\" >> '{log}'\nprintf 'FLATPAK_USER_DIR=%s\\n' \"$FLATPAK_USER_DIR\" >> '{log}'\nwhile [ \"$#\" -gt 1 ] && [ \"$1\" != '-0' ]; do shift; done\n[ \"$#\" -gt 1 ] || exit 3\nprintf 'saved' >> \"$2\"\nexit 0\n",
        log = log.display()
    )
}

/// Amiberry installed only as a Flatpak for this person: the Flatpak's own
/// settings folder with one profile, the application under the person's
/// Flatpak folder, a stand-in `flatpak` program, and no native Amiberry.
/// The `flatpak` program and system-wide Flatpaks are looked for only in
/// this lab (for this test's thread).
fn flatpak_amiberry(lab: &Lab, profile_body: &str) -> Amiberry {
    use crate::launch::amiberry_adf::{AMIBERRY_FLATPAK_APP_ID, TEST_FLATPAK_HOST};
    let base = lab.root.join("amiberry-flatpak");
    let home = base.join("home");
    let config_root = home
        .join(".var/app")
        .join(AMIBERRY_FLATPAK_APP_ID)
        .join("config/amiberry");
    fs::create_dir_all(config_root.join("configs")).unwrap();
    let profile = config_root.join("configs").join("A500.uae");
    fs::write(&profile, profile_body).unwrap();
    let data = base.join("xdg-data");
    deploy_amiberry_flatpak(&data, "build-1");
    let executable = base.join("bin").join("flatpak");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    let log = base.join("launch.log");
    fs::write(&executable, flatpak_stand_in(&log)).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    TEST_FLATPAK_HOST.with(|host| {
        *host.borrow_mut() = Some((vec![base.join("bin")], base.join("system-data")));
    });
    Amiberry {
        roots: AmigaProfileDiscoveryRoots {
            home,
            xdg_config_home: base.join("xdg-config"),
            xdg_data_home: data,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: Default::default(),
        },
        executable,
        profile,
        log,
        sandbox: tempfile::tempdir().unwrap(),
    }
}

/// Owner instruction 19 (2026-12-05): with only Amiberry's Flatpak
/// installed, a verified floppy game is offered and started through
/// `flatpak run`. The Flatpak is shown the scratch configuration, the
/// Kickstart, the kept disk and the private link's folder, and nothing else;
/// `flatpak` is told where the person's Flatpaks are because its HOME is the
/// private workspace; the game saves onto its kept disk, which is there
/// again next time; the original and the person's profile are never changed.
#[test]
fn a_verified_adf_plays_its_kept_disk_through_a_flatpak_amiberry() {
    use crate::launch::amiberry_adf::AMIBERRY_FLATPAK_APP_ID;
    let lab = single();
    let emu = flatpak_amiberry(&lab, &plain(&lab));
    let original = lab.path("amiga", "speedball.adf");
    let disk_before = fs::read(&original).unwrap();
    let profile_before = fs::read(&emu.profile).unwrap();
    let request = offer(&lab, &emu).expect("offered");
    assert_eq!(request.reviewed.request.profile, emu.profile);
    assert_eq!(request.reviewed.request.executable, emu.executable);

    let mut launched = click(&lab, &emu, &request).expect("launched");
    wait(&mut launched.process, Duration::from_secs(10));
    let workspace = launched.workspace.clone();
    let config = workspace.join("config/amiberry.uae");
    let log = fs::read_to_string(&emu.log).unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines.len(), 13, "{log}");
    assert_eq!(lines[0], "run");
    assert_eq!(lines[1], format!("--filesystem={}:ro", config.display()));
    assert_eq!(
        lines[2],
        format!("--filesystem={}:ro", lab.root.join("kick13.rom").display())
    );
    // The kept disk itself is the only thing the Flatpak may write.
    let kept = Path::new(
        lines[3]
            .strip_prefix("--filesystem=")
            .expect("the kept disk's grant"),
    );
    assert!(!lines[3].ends_with(":ro"), "{}", lines[3]);
    assert!(
        kept.starts_with(emu.sandbox.path().join("emuwiz/game-working")),
        "{}",
        kept.display()
    );
    assert_kept_disk(&emu, lines[9]);
    let handed = Path::new(lines[9]);
    assert_eq!(fs::read_link(handed).unwrap(), kept);
    assert_eq!(
        lines[4],
        format!("--filesystem={}:ro", handed.parent().unwrap().display())
    );
    assert_eq!(lines[5], AMIBERRY_FLATPAK_APP_ID);
    assert_eq!(
        lines[6..9],
        ["--config", config.to_str().unwrap(), AMIBERRY_DRIVE0_FLAG]
    );
    assert_eq!(lines[10], AMIBERRY_NO_GUI_FLAG);
    assert_eq!(
        Path::new(lines[11].strip_prefix("HOME=").expect("HOME logged")),
        workspace.as_path()
    );
    assert_eq!(
        Path::new(
            lines[12]
                .strip_prefix("FLATPAK_USER_DIR=")
                .expect("FLATPAK_USER_DIR logged")
        ),
        emu.roots.xdg_data_home.join("flatpak")
    );
    // Nothing of the person's is shown beyond those four grants: not the
    // original, not the profile, not a home folder.
    let original_text = original.to_str().unwrap();
    assert!(!log.contains(original_text), "{log}");
    assert!(!log.contains(emu.profile.to_str().unwrap()), "{log}");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("--filesystem="))
            .count(),
        4
    );
    // The stand-in saved onto the kept disk; the original and the profile
    // are untouched.
    assert!(fs::read(kept).unwrap().ends_with(b"saved"));
    assert_eq!(fs::read(&original).unwrap(), disk_before);
    assert_eq!(fs::read(&emu.profile).unwrap(), profile_before);

    // Closed and opened again: the same kept disk, with what was saved.
    let kept = kept.to_path_buf();
    let again = offer(&lab, &emu).expect("offered again");
    let mut second = click(&lab, &emu, &again).expect("launched again");
    wait(&mut second.process, Duration::from_secs(10));
    let log = fs::read_to_string(&emu.log).unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines[3], format!("--filesystem={}", kept.display()));
    assert!(fs::read(&kept).unwrap().ends_with(b"savedsaved"));
    assert_eq!(fs::read(&original).unwrap(), disk_before);
}

/// The Flatpak that was checked is the Flatpak that is started: an update,
/// a removed Flatpak or a missing `flatpak` program between the check and
/// the click starts nothing.
#[test]
fn a_flatpak_amiberry_that_changed_after_the_check_is_not_started() {
    let lab = single();
    let emu = flatpak_amiberry(&lab, &plain(&lab));
    let request = offer(&lab, &emu).expect("offered");

    deploy_amiberry_flatpak(&emu.roots.xdg_data_home, "build-2");
    assert!(matches!(
        click(&lab, &emu, &request),
        Err(AmiberryAdfRefusal::Changed)
    ));
    // A fresh check binds the new build.
    let updated = offer(&lab, &emu).expect("offered for the new build");
    assert_ne!(updated, request);

    fs::remove_file(&emu.executable).unwrap();
    let refusal = click(&lab, &emu, &updated).err().expect("refused");
    assert!(
        refusal.reason().contains("flatpak program itself"),
        "{}",
        refusal.reason()
    );
    assert!(!emu.log.exists(), "nothing may start");
}
