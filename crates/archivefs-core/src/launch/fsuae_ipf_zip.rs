//! FS-UAE as a per-game alternative for an Amiga IPF disk set in a ZIP.
//!
//! RetroArch's PUAE core is the default for these games. Its save states
//! were shown to corrupt for Turrican II (IPF, HDF and LHA alike) while
//! FS-UAE restored the same game's states correctly (ODYSSEY, 2026-12-02),
//! so the person can choose FS-UAE for a game instead. Nothing here changes
//! the system default.
//!
//! The route reuses the existing pieces and changes nothing the person owns:
//! - the launch key is the ZIP's content-bound `unverified:` key, re-derived
//!   on the very handle the disks are extracted from;
//! - the disks are the same read-only private copy RetroArch would get
//!   ([`crate::zip_cartridge_stage`]), in the same boot order;
//! - the profile, configuration, Kickstart and executable checks are the
//!   shared FS-UAE preflight ([`preflight_fsuae_launch`]);
//! - IPF needs FS-UAE's own CAPSImg plugin, checked fresh at click time; a
//!   missing plugin is a setup step the person performs (EmuWiz writes
//!   nothing into FS-UAE's folders);
//! - the person's FS-UAE configuration is never edited: the disks, the
//!   plugin folder that was checked and a private save-state folder are
//!   command-line options for this launch only. The save-state folder is
//!   per game and per FS-UAE build, so states are never loaded into another
//!   emulator version.

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::launch::amiga_caps_plugin::{fsuae_plugins_dir, require_fsuae_caps_plugin};
use crate::launch::fsuae_adf::{fsuae_adf_config, fsuae_adf_profile_refusal};
use crate::launch::fsuae_execution::{FsUaeLaunchRequest, preflight_fsuae_launch, spawn_fsuae};
use crate::launch::input_projection::VerifiedIdentityFact;
use crate::launch::planning::{CanonicalIdentityStatus, ResolvedIdentity};
use crate::launch::process_spawn::{PreparedProcessCommand, WatchedProcess};
use crate::launch::unverified_media::{is_unverified_key, platform_media_key_of_open_file};
use crate::patch_manager::{AmigaProfile, AmigaProfileDiscoveryRoots};

/// The only system this route starts.
const AMIGA: &str = "Amiga";
/// Largest FS-UAE executable hashed to name its save-state folder.
const MAX_EXECUTABLE_BYTES: u64 = 256 * 1024 * 1024;

/// One FS-UAE launch of one zipped Amiga IPF disk set, bound to the exact
/// ZIP, executable and configuration seen when it was offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsUaeIpfZipLaunchRequest {
    /// The shared FS-UAE request; its content is the ZIP itself.
    pub fsuae: FsUaeLaunchRequest,
    pub roots: AmigaProfileDiscoveryRoots,
    /// The plugins folder FS-UAE uses with this configuration.
    pub plugins_dir: PathBuf,
    /// Where this route keeps FS-UAE save states (inside EmuWiz's data).
    pub states_root: PathBuf,
}

/// Whether `path` is a ZIP that this route can be offered for: filed as
/// Amiga, holding an IPF disk set whose headers name the Amiga.
pub fn is_amiga_ipf_zip(path: &Path, platform_id: &str) -> bool {
    crate::canonical_platform_for_alias(platform_id) == Some(AMIGA)
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        && crate::zip_floppy_set::ipf_set_shows_amiga(path)
}

/// Builds the click-time request for one discovered FS-UAE profile. `game_key`
/// must be the ZIP's own `unverified:` key from the plan. A missing IPF
/// plugin does not refuse here: the candidate stays visible and the planner
/// reports the setup step.
pub fn build_fsuae_ipf_zip_request(
    zip: &Path,
    game_key: &str,
    profile: &AmigaProfile,
    roots: &AmigaProfileDiscoveryRoots,
    states_root: PathBuf,
) -> Result<FsUaeIpfZipLaunchRequest, String> {
    if !is_unverified_key(game_key) {
        return Err("This route only starts a game by its own content key.".into());
    }
    let facts = crate::amiga_game_readiness::profile_facts(profile);
    if let Some(refusal) = fsuae_adf_profile_refusal(profile, &facts) {
        return Err(format!("{refusal:?}"));
    }
    let config = fsuae_adf_config(profile)
        .ok_or("The FS-UAE profile has no configuration to start with.")?
        .to_path_buf();
    let binding = crate::launch::resolve_fsuae_native_launch_binding(profile)
        .map_err(|error| error.detail)?;
    let capture = |path: &Path| {
        crate::launch::process_spawn::capture_file_identity(path)
            .map(|(_, identity)| identity)
            .map_err(|error| error.to_string())
    };
    let plugins_dir = fsuae_plugins_dir(&config, &roots.home);
    Ok(FsUaeIpfZipLaunchRequest {
        fsuae: FsUaeLaunchRequest {
            selected_content_path: zip.to_path_buf(),
            expected_platform_id: AMIGA.into(),
            expected_game_key: game_key.to_string(),
            profile_id: profile.profile_id.clone(),
            content_identity: capture(zip)?,
            executable_identity: capture(&binding.executable)?,
            expected_executable: binding.executable,
            config_identity: capture(&config)?,
            config_path: config,
            caps_backend_available: require_fsuae_caps_plugin(&plugins_dir).is_ok(),
        },
        roots: roots.clone(),
        plugins_dir,
        states_root,
    })
}

/// Games whose save states were shown not to restore under RetroArch PUAE
/// while FS-UAE restored them, by content digest. Only demonstrated results
/// are listed; a game whose test was inconclusive is in neither list.
const PUAE_SAVE_STATE_ISSUES: &[(&str, &str)] = &[(
    // Turrican II - The Final Fight (Europe).zip, No-Intro IPF (ODYSSEY
    // 2026-12-02: PUAE states corrupt on load in IPF, HDF and LHA, in the
    // same session and after a restart; FS-UAE 3.1.66 restored the IPF state
    // in both cases).
    "9f7c918217cb3885",
    "Save states of this game did not restore in RetroArch's PUAE core in testing; FS-UAE restored them. Choose FS-UAE for this game if you use save states.",
)];

/// The recorded save-state note for this game, if any.
pub fn save_state_note(game_key: &str) -> Option<&'static str> {
    let digest = crate::launch::unverified_media::unverified_content_digest(game_key)?;
    PUAE_SAVE_STATE_ISSUES
        .iter()
        .find(|(known, _)| *known == digest)
        .map(|(_, note)| *note)
}

/// The default [`FsUaeIpfZipLaunchRequest::states_root`].
pub fn default_states_root() -> Option<PathBuf> {
    crate::app_dirs::data_dir()
        .ok()
        .map(|data| data.join("emulator-states"))
}

/// `<states root>/fs-uae/<game digest>`: one folder per game, shared by
/// every FS-UAE version, so an emulator update never hides a game's older
/// states. Which version and build wrote each state is recorded beside them
/// (see [`record_states`]) and checked before a launch.
pub fn states_folder(states_root: &Path, game_key: &str) -> PathBuf {
    // The content digest only, so a renamed or moved ZIP keeps its states.
    let game =
        crate::launch::unverified_media::unverified_content_digest(game_key).unwrap_or("unkeyed");
    states_root.join("fs-uae").join(game)
}

/// Why a launch waits for the person: states from another FS-UAE version.
pub const OLDER_STATES_REFUSAL: &str = "This game has save states from another FS-UAE version. Choose \"Try older save states\" first; EmuWiz keeps a backup of them before FS-UAE starts.";

/// FS-UAE writes its states as `.uss` files.
pub fn is_fsuae_state(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("uss"))
}

/// The FS-UAE build at `executable`: its version from its own bytes and its
/// fingerprint. Read only.
pub fn current_build(
    executable: &Path,
) -> Result<crate::save_state_versions::EmulatorBuild, String> {
    Ok(crate::save_state_versions::EmulatorBuild {
        emulator: "FS-UAE".into(),
        version: crate::save_state_versions::version_in_executable(
            executable,
            "FS-UAE ",
            MAX_EXECUTABLE_BYTES,
        ),
        build_sha256: executable_digest(executable)?,
    })
}

fn executable_digest(path: &Path) -> Result<String, String> {
    let file = crate::launch::process_spawn::open_regular_file_nonblocking(path)
        .map_err(|error| format!("FS-UAE could not be read: {error}"))?;
    let mut hasher = Sha256::new();
    let mut reader = file.take(MAX_EXECUTABLE_BYTES);
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| format!("FS-UAE could not be read: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn option(flag: &str, value: &Path) -> std::ffi::OsString {
    let mut argument = std::ffi::OsString::from(flag);
    argument.push(value.as_os_str());
    argument
}

/// The disks of a staged set, boot disk first.
fn staged_disks(
    staged: &crate::zip_cartridge_stage::StagedCartridge,
) -> Result<Vec<PathBuf>, String> {
    let Some(playlist) = staged.playlist() else {
        return Ok(vec![staged.path().to_path_buf()]);
    };
    let folder = playlist.parent().ok_or("The disk list has no folder.")?;
    let text = std::fs::read_to_string(playlist)
        .map_err(|error| format!("The disk list could not be read: {error}"))?;
    let disks: Vec<PathBuf> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| folder.join(line))
        .collect();
    if disks.first().map(PathBuf::as_path) != Some(staged.path()) {
        return Err("The staged disk list does not start with the boot disk.".into());
    }
    Ok(disks)
}

/// Adds this launch's own options after the shared command: every disk of
/// the set as a swappable image, the plugin folder that was checked, and
/// the private save-state folder.
fn add_launch_options(
    command: &mut PreparedProcessCommand,
    disks: &[PathBuf],
    plugins_dir: &Path,
    states: &Path,
) {
    for (index, disk) in disks.iter().enumerate() {
        command
            .arguments
            .push(option(&format!("--floppy-image-{index}="), disk));
    }
    command
        .arguments
        .push(option("--plugins-dir=", plugins_dir));
    command.arguments.push(option("--save-states-dir=", states));
}

/// Revalidates everything, stages the disks and returns the command. The
/// staged copy is returned with it and must outlive the emulator.
pub fn preflight_fsuae_ipf_zip_launch(
    request: &FsUaeIpfZipLaunchRequest,
) -> Result<
    (
        PreparedProcessCommand,
        crate::zip_cartridge_stage::StagedCartridge,
    ),
    String,
> {
    let key = &request.fsuae.expected_game_key;
    if !is_unverified_key(key) || request.fsuae.expected_platform_id != AMIGA {
        return Err("This route only starts an Amiga game by its own content key.".into());
    }
    require_fsuae_caps_plugin(&request.plugins_dir)?;
    let zip = &request.fsuae.selected_content_path;
    let now = crate::launch::process_spawn::capture_file_identity(zip)
        .map_err(|error| format!("The game could not be read: {error}"))?
        .1;
    if now != request.fsuae.content_identity {
        return Err("The game file changed since it was checked; check it again.".into());
    }
    let staged =
        crate::zip_cartridge_stage::stage_zip_cartridge_for_launch_checked(zip, AMIGA, |file| {
            platform_media_key_of_open_file(file, zip, AMIGA).is_some_and(|k| &k == key)
        })
        .map_err(|error| format!("The disks could not be prepared: {error:?}"))?;
    let disks = staged_disks(&staged)?;
    let mut staged_request = request.fsuae.clone();
    staged_request.selected_content_path = staged.path().to_path_buf();
    staged_request.content_identity =
        crate::launch::process_spawn::capture_file_identity(staged.path())
            .map_err(|error| format!("The prepared disk could not be read: {error}"))?
            .1;
    // The plugin was checked above, from the folder passed to FS-UAE below.
    staged_request.caps_backend_available = true;
    let identity = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: AMIGA.into(),
        game_key: key.clone(),
    });
    let facts = [VerifiedIdentityFact::AmigaIdentity(key.clone())];
    let mut command = preflight_fsuae_launch(&staged_request, &request.roots, &identity, &facts)
        .map_err(|error| format!("FS-UAE cannot start this game: {}", error.detail))?;
    let states = states_folder(&request.states_root, key);
    create_private_folder(&states)?;
    let current = current_build(&request.fsuae.expected_executable)?;
    let listed = crate::save_state_versions::entries(&states, &current, &is_fsuae_state);
    if crate::save_state_versions::needs_confirmation(&listed) {
        return Err(OLDER_STATES_REFUSAL.into());
    }
    // States from another version the person chose to try: copy them aside
    // first, so a failed load never damages the originals.
    if listed
        .iter()
        .any(|entry| entry.compatibility != crate::save_state_versions::Compatibility::SameVersion)
    {
        crate::save_state_versions::backup_states(&states, &is_fsuae_state)?;
    }
    crate::save_state_versions::begin_launch(&states, &current, &is_fsuae_state)?;
    add_launch_options(&mut command, &disks, &request.plugins_dir, &states);
    Ok((command, staged))
}

fn create_private_folder(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| format!("The save-state folder could not be created: {error}"))
}

/// Preflight, then spawn. The staged disks are left for the OS temp cleaner
/// because FS-UAE may still be reading them; nothing FS-UAE writes goes
/// there (save states have their own folder).
pub fn preflight_and_launch_fsuae_ipf_zip(
    request: &FsUaeIpfZipLaunchRequest,
) -> Result<WatchedProcess, String> {
    let (command, staged) = preflight_fsuae_ipf_zip_launch(request)?;
    let process =
        spawn_fsuae(&command).map_err(|error| format!("FS-UAE did not start: {error}"))?;
    staged.keep();
    Ok(process)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_are_kept_per_game_for_every_fsuae_version() {
        let root = Path::new("/data/emulator-states");
        let key = "unverified:turrican-ii:1111222233334444";
        let a = states_folder(root, key);
        assert_eq!(
            a,
            Path::new("/data/emulator-states/fs-uae/1111222233334444")
        );
        assert_eq!(
            a,
            states_folder(root, "unverified:renamed:1111222233334444"),
            "a renamed ZIP keeps its states"
        );
        assert_ne!(
            a,
            states_folder(root, "unverified:turrican-ii:5555222233334444"),
            "another game"
        );
    }

    #[test]
    fn only_the_demonstrated_game_carries_the_save_state_note() {
        assert!(
            save_state_note("unverified:turrican-ii---the-final-fight--europe-:9f7c918217cb3885")
                .is_some_and(|note| note.contains("FS-UAE"))
        );
        assert!(save_state_note("unverified:renamed:9f7c918217cb3885").is_some());
        assert_eq!(save_state_note("unverified:gods:0123456789abcdef"), None);
        assert_eq!(save_state_note("Turrican II (Europe)"), None);
    }

    #[test]
    fn every_disk_is_offered_and_the_states_and_plugin_folders_are_this_launchs() {
        let mut command = PreparedProcessCommand {
            executable: PathBuf::from("/usr/bin/fs-uae"),
            arguments: vec![
                "/cfg/Default.fs-uae".into(),
                "--floppy-drive-0=/s/d1.ipf".into(),
            ],
            working_directory: None,
        };
        add_launch_options(
            &mut command,
            &[PathBuf::from("/s/d1.ipf"), PathBuf::from("/s/d2.ipf")],
            Path::new("/p"),
            Path::new("/st"),
        );
        assert_eq!(
            command.arguments,
            [
                "/cfg/Default.fs-uae",
                "--floppy-drive-0=/s/d1.ipf",
                "--floppy-image-0=/s/d1.ipf",
                "--floppy-image-1=/s/d2.ipf",
                "--plugins-dir=/p",
                "--save-states-dir=/st",
            ]
            .map(std::ffi::OsString::from)
        );
    }

    #[test]
    fn only_a_content_key_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Game.zip");
        std::fs::write(&file, b"zip").unwrap();
        let identity = crate::launch::process_spawn::capture_file_identity(&file)
            .unwrap()
            .1;
        let roots = AmigaProfileDiscoveryRoots {
            home: dir.path().into(),
            xdg_config_home: dir.path().into(),
            xdg_data_home: dir.path().into(),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: Default::default(),
        };
        let request = FsUaeIpfZipLaunchRequest {
            fsuae: FsUaeLaunchRequest {
                selected_content_path: file.clone(),
                expected_platform_id: AMIGA.into(),
                expected_game_key: "Turrican II (Europe)".into(),
                profile_id: "p".into(),
                content_identity: identity,
                executable_identity: identity,
                expected_executable: file.clone(),
                config_identity: identity,
                config_path: file,
                caps_backend_available: true,
            },
            roots,
            plugins_dir: dir.path().join("Plugins"),
            states_root: dir.path().join("states"),
        };
        let error = preflight_fsuae_ipf_zip_launch(&request).unwrap_err();
        assert!(error.contains("content key"), "{error}");
        assert!(!dir.path().join("states").exists(), "nothing written");
    }
}
