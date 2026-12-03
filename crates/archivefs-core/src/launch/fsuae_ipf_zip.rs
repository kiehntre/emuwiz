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
/// Why a ZIP is not started through this route.
pub const NOT_AN_AMIGA_IPF_SET: &str =
    "This ZIP is not a set of IPF disks whose own headers name the Amiga.";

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
    if !is_amiga_ipf_zip(zip, AMIGA) {
        return Err(NOT_AN_AMIGA_IPF_SET.into());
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

/// The FS-UAE build that would start: the version it states in its own
/// bytes, and the SHA-256 of the executable (kept for the Save Manager's
/// compatibility record).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsUaeBuild {
    pub version: Option<String>,
    pub build_sha256: String,
}

impl FsUaeBuild {
    /// The states folder name for this build: its version, or
    /// `unknown-<build>` when it states none.
    pub fn folder_name(&self) -> String {
        match &self.version {
            Some(version) => version.clone(),
            None => format!(
                "unknown-{}",
                self.build_sha256.chars().take(16).collect::<String>()
            ),
        }
    }
}

/// `<states root>/fs-uae/<FS-UAE version>/<game digest>`.
///
/// Until the Save Manager's shared compatibility check covers FS-UAE (owner
/// 2026-12-02), each FS-UAE version keeps its own folder per game: an update
/// starts a new one, so older states are never overwritten and never loaded
/// automatically into a version that may not read them. They stay on disk
/// and are listed ([`states_from_other_versions`]). The content digest alone
/// names the game, so a renamed or moved ZIP keeps its states.
/// The folder under the states root that holds one folder per FS-UAE version.
pub(crate) const FSUAE_FOLDER: &str = "fs-uae";

pub fn states_folder(states_root: &Path, build: &FsUaeBuild, game_key: &str) -> PathBuf {
    states_root
        .join(FSUAE_FOLDER)
        .join(build.folder_name())
        .join(game_folder(game_key))
}

pub(crate) fn game_folder(game_key: &str) -> &str {
    crate::launch::unverified_media::unverified_content_digest(game_key).unwrap_or("unkeyed")
}

/// FS-UAE writes its states as `.uss` files.
pub fn is_fsuae_state(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("uss"))
}

fn count_states(folder: &Path) -> usize {
    std::fs::read_dir(folder).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .filter(|entry| is_fsuae_state(&entry.path()))
            .count()
    })
}

/// How many states this game has in the folder `build` uses. Read only.
pub fn states_for_this_version(states_root: &Path, build: &FsUaeBuild, game_key: &str) -> usize {
    count_states(&states_folder(states_root, build, game_key))
}

/// This game's states kept from other FS-UAE versions, as
/// `(version folder, number of states)`. Read only.
pub fn states_from_other_versions(
    states_root: &Path,
    build: &FsUaeBuild,
    game_key: &str,
) -> Vec<(String, usize)> {
    let current = build.folder_name();
    let Ok(versions) = std::fs::read_dir(states_root.join(FSUAE_FOLDER)) else {
        return Vec::new();
    };
    let mut found: Vec<(String, usize)> = versions
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            if name == current || name == super::fsuae_disk_progress::PROGRESS_FOLDER {
                return None;
            }
            let count = count_states(&entry.path().join(game_folder(game_key)));
            (count > 0).then_some((name, count))
        })
        .collect();
    found.sort();
    found
}

/// The FS-UAE build at `executable`. Read only; never runs the program.
pub fn current_build(executable: &Path) -> Result<FsUaeBuild, String> {
    Ok(FsUaeBuild {
        version: version_in_executable(executable),
        build_sha256: executable_digest(executable)?,
    })
}

/// The version FS-UAE states in its own bytes (`FS-UAE 3.1.66`): digits and
/// dots only, so it is always a safe folder name.
fn version_in_executable(path: &Path) -> Option<String> {
    let file = crate::launch::process_spawn::open_regular_file_nonblocking(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_EXECUTABLE_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    version_after_marker(&bytes)
}

fn version_after_marker(bytes: &[u8]) -> Option<String> {
    const MARKER: &[u8] = b"FS-UAE ";
    bytes
        .windows(MARKER.len())
        .enumerate()
        .filter(|(_, window)| *window == MARKER)
        .find_map(|(at, _)| {
            let version: String = bytes[at + MARKER.len()..]
                .iter()
                .take(32)
                .take_while(|b| b.is_ascii_digit() || **b == b'.')
                .map(|b| char::from(*b))
                .collect();
            let parts: Vec<&str> = version.split('.').collect();
            (parts.len() >= 2 && parts.iter().all(|part| !part.is_empty())).then_some(version)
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
    // FS-UAE keeps save states and disk overlays (`.sdf`, the game's own
    // disk writes) together in `<save states dir>/<state dir name>/`
    // (measured, FS-UAE 3.1.66); naming both puts them in `states` itself.
    if let (Some(parent), Some(name)) = (states.parent(), states.file_name()) {
        command.arguments.push(option("--save-states-dir=", parent));
        command
            .arguments
            .push(option("--state-dir-name=", Path::new(name)));
    }
}

/// Whether `path` is an FS-UAE disk overlay: the writes a game made to a
/// disk, kept beside the save states.
pub fn is_fsuae_overlay(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("sdf"))
}

/// Points the shared command's boot disk at its kept copy.
fn use_kept_boot_disk(
    command: &mut PreparedProcessCommand,
    staged: &Path,
    kept: &Path,
) -> Result<(), String> {
    let staged = option("--floppy-drive-0=", staged);
    let mut found = command
        .arguments
        .iter_mut()
        .filter(|argument| **argument == staged);
    match (found.next(), found.next()) {
        (Some(argument), None) => {
            *argument = option("--floppy-drive-0=", kept);
            Ok(())
        }
        _ => Err("The FS-UAE command does not name the boot disk exactly once.".into()),
    }
}

/// Revalidates everything, then starts FS-UAE from EmuWiz's kept copy of the
/// disks (`game_working_copy`): the same disks always have the same paths,
/// which FS-UAE's save states record, so a state restores after a restart.
pub fn preflight_fsuae_ipf_zip_launch(
    request: &FsUaeIpfZipLaunchRequest,
) -> Result<PreparedProcessCommand, String> {
    let key = &request.fsuae.expected_game_key;
    if !is_unverified_key(key) || request.fsuae.expected_platform_id != AMIGA {
        return Err("This route only starts an Amiga game by its own content key.".into());
    }
    require_fsuae_caps_plugin(&request.plugins_dir)?;
    let zip = &request.fsuae.selected_content_path;
    // Read again at Play: every disk's own header must still name the Amiga.
    if !is_amiga_ipf_zip(zip, AMIGA) {
        return Err(NOT_AN_AMIGA_IPF_SET.into());
    }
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
    let build = current_build(&request.fsuae.expected_executable)?;
    // Every check has passed: only now is anything kept or written. Disk
    // progress first, since it may still wait for the person's choice.
    super::fsuae_disk_progress::prepare_for_launch(&request.states_root, &build, key)?;
    let kept = super::game_working_copy::keep_staged_disks(AMIGA, "FS-UAE", zip, &disks)
        .map_err(|error| format!("The disks could not be kept for FS-UAE: {error}"))?;
    use_kept_boot_disk(&mut command, staged.path(), &kept[0])?;
    let states = states_folder(&request.states_root, &build, key);
    create_private_folder(&states)?;
    add_launch_options(&mut command, &kept, &request.plugins_dir, &states);
    Ok(command)
}

pub(crate) fn create_private_folder(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| format!("The save-state folder could not be created: {error}"))
}

/// A running FS-UAE game. When FS-UAE exits normally, the disk progress the
/// run made is taken into the game's canonical copy
/// ([`super::fsuae_disk_progress`]); after any other exit it is taken in at
/// the next launch instead.
pub struct FsUaeIpfZipSession {
    process: WatchedProcess,
    states_root: PathBuf,
    game_key: String,
    saved: Option<Result<(), String>>,
}

impl FsUaeIpfZipSession {
    pub fn poll(&mut self) -> Option<&crate::launch::process_spawn::ProcessExitReport> {
        let report = self.process.poll()?;
        let normal = report.status.as_ref().is_ok_and(|status| status.success());
        if self.saved.is_none() {
            self.saved = Some(if normal {
                super::fsuae_disk_progress::save_after_exit(&self.states_root, &self.game_key)
            } else {
                Ok(())
            });
        }
        self.process.exit_report()
    }

    /// The result of taking the run's disk progress in, once it has exited.
    pub fn progress_saved(&self) -> Option<&Result<(), String>> {
        self.saved.as_ref()
    }
}

/// Preflight, then spawn.
pub fn preflight_and_launch_fsuae_ipf_zip(
    request: &FsUaeIpfZipLaunchRequest,
) -> Result<FsUaeIpfZipSession, String> {
    let command = preflight_fsuae_ipf_zip_launch(request)?;
    let process =
        spawn_fsuae(&command).map_err(|error| format!("FS-UAE did not start: {error}"))?;
    Ok(FsUaeIpfZipSession {
        process,
        states_root: request.states_root.clone(),
        game_key: request.fsuae.expected_game_key.clone(),
        saved: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(version: Option<&str>) -> FsUaeBuild {
        FsUaeBuild {
            version: version.map(str::to_owned),
            build_sha256: "abcdef0123456789ffff".into(),
        }
    }

    #[test]
    fn each_fsuae_version_keeps_its_own_states_per_game() {
        let root = Path::new("/data/emulator-states");
        let key = "unverified:turrican-ii:1111222233334444";
        let a = states_folder(root, &build(Some("3.1.66")), key);
        assert_eq!(
            a,
            Path::new("/data/emulator-states/fs-uae/3.1.66/1111222233334444")
        );
        assert_eq!(
            a,
            states_folder(
                root,
                &build(Some("3.1.66")),
                "unverified:renamed:1111222233334444"
            ),
            "a renamed ZIP keeps its states"
        );
        assert_ne!(
            a,
            states_folder(root, &build(Some("3.2.0")), key),
            "an update starts a new folder, never writing over older states"
        );
        assert_eq!(
            states_folder(root, &build(None), key),
            Path::new("/data/emulator-states/fs-uae/unknown-abcdef0123456789/1111222233334444")
        );
    }

    #[test]
    fn older_versions_states_are_listed_not_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let key = "unverified:turrican-ii:1111222233334444";
        let old = states_folder(dir.path(), &build(Some("3.1.66")), key);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("Turrican II_1.uss"), b"s").unwrap();
        std::fs::write(old.join("Turrican II_2.uss"), b"s").unwrap();
        std::fs::write(old.join("notes.txt"), b"x").unwrap();
        let other_game = states_folder(
            dir.path(),
            &build(Some("3.1.66")),
            "unverified:gods:9999222233334444",
        );
        std::fs::create_dir_all(&other_game).unwrap();
        std::fs::write(other_game.join("Gods_1.uss"), b"s").unwrap();
        let new = build(Some("3.2.0"));
        assert_eq!(states_for_this_version(dir.path(), &new, key), 0);
        assert_eq!(
            states_from_other_versions(dir.path(), &new, key),
            vec![("3.1.66".to_string(), 2)]
        );
        assert!(states_from_other_versions(dir.path(), &build(Some("3.1.66")), key).is_empty());
    }

    #[test]
    fn the_version_is_read_from_fsuaes_own_bytes() {
        assert_eq!(
            version_after_marker(b"\x7fELF..FS-UAE beta FS-UAE 3.1.66\0").as_deref(),
            Some("3.1.66")
        );
        assert_eq!(version_after_marker(b"FS-UAE 3 FS-UAE ../x"), None);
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
            Path::new("/st/3.1.66/g"),
        );
        assert_eq!(
            command.arguments,
            [
                "/cfg/Default.fs-uae",
                "--floppy-drive-0=/s/d1.ipf",
                "--floppy-image-0=/s/d1.ipf",
                "--floppy-image-1=/s/d2.ipf",
                "--plugins-dir=/p",
                "--save-states-dir=/st/3.1.66",
                "--state-dir-name=g",
            ]
            .map(std::ffi::OsString::from)
        );
    }

    #[test]
    fn the_boot_disk_is_pointed_at_its_kept_copy_exactly_once() {
        let mut command = PreparedProcessCommand {
            executable: PathBuf::from("/usr/bin/fs-uae"),
            arguments: vec!["--floppy-drive-0=/tmp/x/d1.ipf".into()],
            working_directory: None,
        };
        use_kept_boot_disk(
            &mut command,
            Path::new("/tmp/x/d1.ipf"),
            Path::new("/k/01/d1.ipf"),
        )
        .unwrap();
        assert_eq!(command.arguments, ["--floppy-drive-0=/k/01/d1.ipf"]);
        assert!(
            use_kept_boot_disk(
                &mut command,
                Path::new("/tmp/x/d1.ipf"),
                Path::new("/k/d1.ipf")
            )
            .is_err(),
            "a command that does not name the staged disk is refused"
        );
    }

    /// The route is offered, and started, only for a ZIP whose every disk
    /// names the Amiga in its own IPF header; the folder alone is not enough.
    #[test]
    fn only_a_zip_of_amiga_ipf_disks_is_this_routes() {
        use crate::ipf_info::tests::ipf_naming;
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let zip_of = |name: &str, platforms: &[u32]| {
            let path = dir.path().join(name);
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            zip.start_file("Disk1.ipf", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&ipf_naming(platforms)).unwrap();
            zip.finish().unwrap();
            path
        };
        assert!(is_amiga_ipf_zip(&zip_of("Amiga.zip", &[1]), AMIGA));
        assert!(!is_amiga_ipf_zip(&zip_of("AtariST.zip", &[2]), AMIGA));
        assert!(!is_amiga_ipf_zip(&zip_of("Amiga2.zip", &[1]), "AtariST"));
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
