//! Fresh Mesen preflight: re-discovers the profile and revalidates both exact
//! files immediately before `Command::new`, without a shell.
//!
//! Play runs Mesen in a private, disposable session (the shared launch
//! sandbox, as for Amiberry, Atari800, Caprice32 and Hatari): a scratch `HOME`
//! and `XDG_*` tree, a private copy of the game, a reviewed copy of the
//! person's settings and a copy of their Firmware folder as Mesen's home, and
//! a short private `TMPDIR`. Mesen never gets the original game path or the
//! person's profile. The configuration is temporary; the game's battery
//! saves and save states are not: the session's settings point Mesen's save
//! and save-state folders at one persistent folder per game under EmuWiz's
//! data folder ([`mesen_game_saves`], as Snes9x's `snes9x-saves`), so
//! progress stays between launches. Everything else Mesen writes is
//! discarded with the session.
//!
//! The version evidence the person recorded with the explicit check
//! ([`super::mesen_version`]) is part of the request: the preflight requires
//! it to name the bound executable, to be Mesen 2, and to hash to the bytes
//! that are about to run. Re-discovery alone cannot supply it.
use crate::launch::mesen_command::{
    MESEN_DO_NOT_SAVE_SETTINGS, MESEN_SUPPORTED_PLATFORM_IDS, direct_mesen_extension,
};
use crate::launch::mesen_nes_zip::{MesenNesCatalogueEvidence, MesenNesRoute};
use crate::launch::planning::CanonicalIdentityStatus;
use crate::launch::process_spawn::{
    self, CapturedFileIdentity, GracefulStopOutcome, GracefulStopScope, PreparedProcessCommand,
    WatchedProcess,
};
use crate::launch::safe_launch_sandbox::{
    CleanupReport, ConfigIsolation, LaunchMediaSafety, LaunchMediaSafetyDeclaration, MediaKind,
    MediaMember, MediaRole, PersistentStatePolicy, ProfileSeed, SafeLaunchSandboxError,
    SandboxManager, SandboxedProcess, plan_sandbox,
};
use crate::patch_manager::{
    MesenProfile, MesenProfileDiscoveryRoots, discover_mesen_profiles,
    resolve_mesen_native_launch_binding,
};
use std::fs;
use std::path::{Path, PathBuf};
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MesenLaunchRequest {
    pub selected_content_path: PathBuf,
    pub expected_platform_id: String,
    pub expected_game_key: String,
    pub profile_id: String,
    pub expected_executable: PathBuf,
    pub content_identity: CapturedFileIdentity,
    pub executable_identity: CapturedFileIdentity,
    pub config_identity: CapturedFileIdentity,
    pub expected_firmware_sha256: Option<String>,
    /// The recorded explicit version check of `expected_executable`.
    pub version_evidence: crate::launch::version_probe::VersionEvidence,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MesenLaunchPreflightErrorKind {
    ContentPathNotAbsolute,
    ContentNotFound,
    ContentIsSymlink,
    ContentNotRegularFile,
    ContentFormatUnsupported,
    ContentChangedBeforeSpawn,
    IdentityUnresolved,
    IdentityMismatch,
    ProfileNotFound,
    ProfileIneligible,
    BindingUnavailable,
    BindingDrift,
    ConfigurationChanged,
    FirmwareNotReady,
    UnsupportedExecutable,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MesenLaunchPreflightError {
    pub kind: MesenLaunchPreflightErrorKind,
    pub detail: String,
}
fn err(
    kind: MesenLaunchPreflightErrorKind,
    detail: impl Into<String>,
) -> MesenLaunchPreflightError {
    MesenLaunchPreflightError {
        kind,
        detail: detail.into(),
    }
}
fn file(path: &Path) -> Result<CapturedFileIdentity, MesenLaunchPreflightError> {
    let m = fs::symlink_metadata(path).map_err(|e| {
        err(
            MesenLaunchPreflightErrorKind::ContentNotFound,
            e.to_string(),
        )
    })?;
    if m.file_type().is_symlink() {
        return Err(err(
            MesenLaunchPreflightErrorKind::ContentIsSymlink,
            "path is a symlink",
        ));
    }
    if !m.is_file() {
        return Err(err(
            MesenLaunchPreflightErrorKind::ContentNotRegularFile,
            "path is not a regular file",
        ));
    }
    Ok(CapturedFileIdentity::capture(&m))
}
pub fn preflight_mesen_launch(
    r: &MesenLaunchRequest,
    roots: &MesenProfileDiscoveryRoots,
    identity: &CanonicalIdentityStatus,
) -> Result<PreparedProcessCommand, MesenLaunchPreflightError> {
    preflight(r, roots, identity, None)
}

/// The checks of [`preflight_mesen_launch`]; `staged` names the route that
/// prepared an extracted zipped NES file, which decides how that file (never
/// the ZIP) is held to the media and identity contract.
fn preflight(
    r: &MesenLaunchRequest,
    roots: &MesenProfileDiscoveryRoots,
    identity: &CanonicalIdentityStatus,
    staged: Option<&MesenNesRoute>,
) -> Result<PreparedProcessCommand, MesenLaunchPreflightError> {
    if !r.selected_content_path.is_absolute() {
        return Err(err(
            MesenLaunchPreflightErrorKind::ContentPathNotAbsolute,
            "selected content must be absolute",
        ));
    }
    if !MESEN_SUPPORTED_PLATFORM_IDS.contains(&r.expected_platform_id.as_str())
        || !direct_mesen_extension(&r.selected_content_path, &r.expected_platform_id)
    {
        return Err(err(
            MesenLaunchPreflightErrorKind::ContentFormatUnsupported,
            "content is not an authorized direct Mesen form",
        ));
    }
    if file(&r.selected_content_path)? != r.content_identity {
        return Err(err(
            MesenLaunchPreflightErrorKind::ContentChangedBeforeSpawn,
            "content changed since authorization",
        ));
    }
    let x = match identity {
        CanonicalIdentityStatus::Resolved(x) => x,
        CanonicalIdentityStatus::Unknown => {
            return Err(err(
                MesenLaunchPreflightErrorKind::IdentityUnresolved,
                "identity unresolved",
            ));
        }
        CanonicalIdentityStatus::Conflicting => {
            return Err(err(
                MesenLaunchPreflightErrorKind::IdentityMismatch,
                "identity conflicts",
            ));
        }
    };
    if x.platform_id != r.expected_platform_id || x.game_key != r.expected_game_key {
        return Err(err(
            MesenLaunchPreflightErrorKind::IdentityMismatch,
            "identity changed since authorization",
        ));
    }
    let p = discover_mesen_profiles(roots)
        .profiles
        .into_iter()
        .find(|p| p.profile_id == r.profile_id)
        .ok_or_else(|| {
            err(
                MesenLaunchPreflightErrorKind::ProfileNotFound,
                "Mesen profile was not rediscovered",
            )
        })?;
    if !p.eligible {
        return Err(err(
            MesenLaunchPreflightErrorKind::ProfileIneligible,
            p.blocker.unwrap_or_else(|| "profile is ineligible".into()),
        ));
    }
    if file(&p.config_path).map_err(|e| {
        err(
            MesenLaunchPreflightErrorKind::ConfigurationChanged,
            e.detail,
        )
    })? != r.config_identity
    {
        return Err(err(
            MesenLaunchPreflightErrorKind::ConfigurationChanged,
            "settings changed since authorization",
        ));
    }
    let b = resolve_mesen_native_launch_binding(&p)
        .map_err(|e| err(MesenLaunchPreflightErrorKind::BindingUnavailable, e.detail))?;
    if !p.executable_candidates.iter().any(|e| {
        e.path == b.executable && e.version.as_deref().is_some_and(|v| v.starts_with("2."))
    }) {
        return Err(err(
            MesenLaunchPreflightErrorKind::UnsupportedExecutable,
            "Mesen 2 executable evidence is unavailable; a filename and executable bit do not establish the supported launch contract",
        ));
    }
    if b.executable != r.expected_executable {
        return Err(err(
            MesenLaunchPreflightErrorKind::BindingDrift,
            "executable binding drifted",
        ));
    }
    if file(&b.executable)
        .map_err(|e| err(MesenLaunchPreflightErrorKind::BindingDrift, e.detail))?
        != r.executable_identity
    {
        return Err(err(
            MesenLaunchPreflightErrorKind::BindingDrift,
            "executable changed since authorization",
        ));
    }
    if r.version_evidence.executable != b.executable
        || !crate::launch::mesen_version::is_supported(&r.version_evidence)
    {
        return Err(err(
            MesenLaunchPreflightErrorKind::UnsupportedExecutable,
            "the recorded Mesen version check does not establish Mesen 2 for this executable",
        ));
    }
    if !r.version_evidence.bytes_match(&b.executable) {
        return Err(err(
            MesenLaunchPreflightErrorKind::UnsupportedExecutable,
            "the Mesen program changed since its version was checked; check its version again",
        ));
    }
    crate::launch::mesen_nes::validate_mesen_profile_binding(&p, roots, &b.executable)
        .map_err(|e| err(MesenLaunchPreflightErrorKind::ConfigurationChanged, e))?;
    if r.expected_platform_id == "NES" {
        // A headerless file is accepted only on the native route, held to
        // the bound profile's own database; everything else, including a
        // file built with a catalogue header, to the shared iNES parser.
        match staged {
            Some(MesenNesRoute::Native) => {
                super::mesen_nes_zip::check_native_staged_nes(&r.selected_content_path, &p)
            }
            _ => super::mesen_nes::validate_mesen_nes_media(&r.selected_content_path),
        }
        .map_err(|e| err(MesenLaunchPreflightErrorKind::ContentFormatUnsupported, e))?;
        if let Some(MesenNesRoute::VerifiedHeader {
            headered_sha256, ..
        }) = staged
        {
            // The whole file is the catalogue's; the cartridge data after
            // the header is the authorized game.
            super::mesen_nes_zip::check_verified_header_staged_nes(
                &r.selected_content_path,
                headered_sha256,
                &x.game_key,
            )
            .map_err(|e| err(MesenLaunchPreflightErrorKind::IdentityMismatch, e))?;
        } else {
            let report = crate::game_identity::inspect_catalogued_game_identity(
                &r.selected_content_path,
                Some("NES"),
            );
            let (fresh, _) = super::evidence_bridge::canonical_identity_from_game_report(&report);
            if &fresh != identity {
                return Err(err(
                    MesenLaunchPreflightErrorKind::IdentityMismatch,
                    "fresh NES/FDS content identity differs from the authorized game",
                ));
            }
        }
        let firmware = super::mesen_nes::inspect_mesen_nes_firmware(&p, &r.selected_content_path);
        if !matches!(
            firmware.firmware,
            super::readiness::FirmwareReadiness::Verified
                | super::readiness::FirmwareReadiness::NotRequired
        ) || firmware.firmware_sha256 != r.expected_firmware_sha256
        {
            return Err(err(
                MesenLaunchPreflightErrorKind::FirmwareNotReady,
                firmware.detail,
            ));
        }
    }
    if file(&r.selected_content_path)? != r.content_identity {
        return Err(err(
            MesenLaunchPreflightErrorKind::ContentChangedBeforeSpawn,
            "content changed immediately before spawn",
        ));
    }
    Ok(PreparedProcessCommand {
        executable: b.executable,
        arguments: std::iter::once(MESEN_DO_NOT_SAVE_SETTINGS.into())
            .chain(
                super::mesen_nes::MESEN_SAFE_MEDIA_SWITCHES
                    .iter()
                    .map(std::ffi::OsString::from),
            )
            .chain(std::iter::once(
                r.selected_content_path.clone().into_os_string(),
            ))
            .collect(),
        working_directory: None,
    })
}
/// Shown wherever Mesen Play is offered.
pub const MESEN_DISPOSABLE_WARNING: &str = "Mesen plays a private copy of this game in a temporary session, with a copy of your Mesen settings and Firmware folder. The game's battery saves and save states are kept by EmuWiz for this game and come back next time; screenshots and other files are discarded when Mesen closes. Your original game file and your Mesen profile are never changed.";

/// The folders of Mesen's home that hold the player's progress, with the
/// settings that point Mesen at another folder for them.
const KEPT_FOLDERS: [(&str, &str, &str); 2] = [
    ("Saves", "OverrideSaveDataFolder", "SaveDataFolder"),
    ("SaveStates", "OverrideSaveStateFolder", "SaveStateFolder"),
];
const MAX_IMPORTED_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_IMPORTED_FILES: usize = 64;

/// The persistent folder holding the battery saves (`Saves/`) and save
/// states (`SaveStates/`) of the game with `game_key`, named by a digest of
/// the key as Snes9x's `snes9x-saves/<digest>` is. Mesen writes there
/// directly: the session's settings name these folders.
pub fn mesen_game_saves(saves_root: &Path, game_key: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(game_key.as_bytes());
    saves_root.join(
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
    )
}

fn private_folder(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    if fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(std::io::Error::other("a game save folder is not a folder"))
    }
}

/// Where the person's own Mesen keeps `folder`: its setting if it names an
/// absolute folder, else its home.
fn profile_folder(
    profile: &MesenProfile,
    settings: &serde_json::Value,
    (folder, override_key, path_key): (&str, &str, &str),
) -> PathBuf {
    let preferences = &settings["Preferences"];
    if preferences[override_key] == serde_json::Value::Bool(true)
        && let Some(path) = preferences[path_key]
            .as_str()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    {
        return path;
    }
    profile.configuration_path.join(folder)
}

/// Whether `rest` (a save file name after the game's stem) is one of
/// Mesen's names for that game: `.sav`/`.ips`-style or a numbered state.
fn is_game_save_suffix(rest: &str) -> bool {
    let extension =
        |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric());
    if let Some(ext) = rest.strip_prefix('.') {
        return extension(ext);
    }
    rest.strip_prefix('_')
        .and_then(|slot| slot.strip_suffix(".mss"))
        .is_some_and(|slot| !slot.is_empty() && slot.bytes().all(|b| b.is_ascii_digit()))
}

/// Makes the game's persistent save folders and, the first time only,
/// copies in the person's own saves for this game from their Mesen profile
/// (Mesen named them after the game's file, `stem`). The profile is only
/// read. A file already in the game's folder is never replaced.
fn prepare_game_saves(
    kept: &Path,
    profile: &MesenProfile,
    settings: &serde_json::Value,
    stem: &str,
) -> std::io::Result<()> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    for kind in KEPT_FOLDERS {
        let into = kept.join(kind.0);
        private_folder(&into)?;
        let from = profile_folder(profile, settings, kind);
        if !fs::symlink_metadata(&from).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let mut count = 0;
        for entry in fs::read_dir(&from)?.flatten() {
            let name = entry.file_name();
            let Some(rest) = name.to_str().and_then(|name| name.strip_prefix(stem)) else {
                continue;
            };
            if !is_game_save_suffix(rest) || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            count += 1;
            if count > MAX_IMPORTED_FILES {
                break;
            }
            let target = into.join(format!("primary-00{rest}"));
            if fs::symlink_metadata(&target).is_ok() {
                continue;
            }
            let Ok(file) = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(entry.path())
            else {
                continue;
            };
            if !file
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_IMPORTED_FILE_BYTES)
            {
                continue;
            }
            let mut bytes = Vec::new();
            file.take(MAX_IMPORTED_FILE_BYTES + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_IMPORTED_FILE_BYTES {
                continue;
            }
            match crate::atomic_text::create_new_private(&target, &bytes) {
                Ok(()) => {}
                Err(_) if fs::symlink_metadata(&target).is_ok() => {}
                Err(error) => return Err(std::io::Error::other(error.to_string())),
            }
        }
    }
    Ok(())
}

const SESSION: LaunchMediaSafetyDeclaration = LaunchMediaSafetyDeclaration {
    safety: LaunchMediaSafety::ScratchCopyWithIsolatedConfig,
    config_isolation: ConfigIsolation::XdgEnvironment,
    persistent_state: PersistentStatePolicy::DisposableSession,
};

/// Mesen's home in the session: Mesen uses `$XDG_CONFIG_HOME/Mesen2`, and the
/// sandbox points `XDG_CONFIG_HOME` at the workspace's `config` folder.
const SESSION_HOME: &str = "config/Mesen2";
const MAX_FIRMWARE_FILES: usize = 64;
const MAX_FIRMWARE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_FIRMWARE_BYTES: u64 = 64 * 1024 * 1024;

/// A started Mesen in its private session. The sandbox removes the session
/// folder after Mesen exits. The private extracted copy of a zipped NES game
/// and the private temporary folder are removed only after [`Self::poll`]
/// has seen the exit; dropped while Mesen still runs, both are kept.
pub struct LaunchedMesenProcess {
    /// Diagnostic only.
    pub pid: u32,
    /// The private session folder Mesen runs in.
    pub workspace: PathBuf,
    session: SandboxedProcess,
    staged: Option<crate::zip_cartridge_stage::StagedCartridge>,
    private_tmp: Option<tempfile::TempDir>,
    stop: Option<GracefulStopOutcome>,
}

impl Drop for LaunchedMesenProcess {
    fn drop(&mut self) {
        // Never delete a copy while Mesen may still be reading it.
        if self.session.process.is_running() {
            if let Some(staged) = self.staged.take() {
                staged.keep();
            }
            if let Some(private_tmp) = self.private_tmp.take() {
                let _ = private_tmp.keep();
            }
        }
    }
}

impl LaunchedMesenProcess {
    /// Non-blocking; safe every frame. Once the exit is seen, the extracted
    /// copy (if any) and the private temporary folder are removed.
    pub fn poll(&mut self) -> Option<&process_spawn::ProcessExitReport> {
        if self.session.process.poll().is_some() {
            self.staged = None;
            self.private_tmp = None;
        }
        self.session.process.poll()
    }

    pub fn is_running(&self) -> bool {
        self.session.process.is_running()
    }

    pub fn exit_report(&self) -> Option<&process_spawn::ProcessExitReport> {
        self.session.process.exit_report()
    }

    /// The extracted file the session's copy was made from, while it is kept.
    pub fn staged_path(&self) -> Option<&Path> {
        self.staged.as_ref().map(|staged| staged.path())
    }

    /// Stop: one normal termination request to the Mesen EmuWiz started,
    /// through its owned process handle (never a PID or a name). Mesen is
    /// started with SDL's signal handlers off, so it ends on it; the session
    /// is disposable, so nothing that would have been kept is lost. Asking
    /// again returns the first answer.
    pub fn request_stop(&mut self) -> GracefulStopOutcome {
        if let Some(outcome) = self.stop {
            return outcome;
        }
        let outcome = self
            .session
            .process
            .request_graceful_stop(GracefulStopScope::LaunchedChild, std::time::Duration::ZERO);
        self.stop = Some(outcome);
        outcome
    }

    /// The answer to Stop, once it was pressed.
    pub fn stop_outcome(&self) -> Option<GracefulStopOutcome> {
        self.stop
    }

    /// Whether the session folder has been removed yet.
    pub fn cleanup_outcome(&self) -> crate::launch::safe_launch_sandbox::CleanupOutcome {
        self.session.cleanup_outcome()
    }
}

/// Every check, then Mesen in its private session. A zipped NES cartridge is
/// first extracted to a private folder and prepared by its route
/// ([`super::mesen_nes_zip`]); `catalogue` is asked only for a headerless
/// member. Any other content is preflighted exactly as
/// [`preflight_mesen_launch`] does.
pub fn preflight_and_launch_mesen(
    r: &MesenLaunchRequest,
    roots: &MesenProfileDiscoveryRoots,
    identity: &CanonicalIdentityStatus,
    catalogue: impl FnOnce() -> MesenNesCatalogueEvidence,
) -> Result<LaunchedMesenProcess, MesenLaunchPreflightError> {
    let saves_root = crate::app_dirs::data_dir()
        .map_err(|error| {
            err(
                MesenLaunchPreflightErrorKind::ContentChangedBeforeSpawn,
                format!("EmuWiz has no data folder to keep this game's saves in: {error}"),
            )
        })?
        .join("mesen-saves");
    launch_mesen_with(
        r,
        roots,
        identity,
        catalogue,
        SandboxManager::from_environment,
        &saves_root,
    )
}

/// [`preflight_and_launch_mesen`] with an explicit sandbox root and folder
/// for kept saves.
pub fn launch_mesen_with(
    r: &MesenLaunchRequest,
    roots: &MesenProfileDiscoveryRoots,
    identity: &CanonicalIdentityStatus,
    catalogue: impl FnOnce() -> MesenNesCatalogueEvidence,
    open_manager: impl FnOnce() -> Result<(SandboxManager, CleanupReport), SafeLaunchSandboxError>,
    saves_root: &Path,
) -> Result<LaunchedMesenProcess, MesenLaunchPreflightError> {
    let (command, staged) = if is_zipped_nes(r) {
        let (command, staged) = prepare_zipped_nes(r, roots, identity, catalogue)?;
        (command, Some(staged))
    } else {
        (preflight_mesen_launch(r, roots, identity)?, None)
    };
    let content = staged
        .as_ref()
        .map_or(r.selected_content_path.clone(), |staged| {
            staged.path().to_path_buf()
        });
    let kept = mesen_game_saves(saves_root, &r.expected_game_key);
    let (session, workspace, private_tmp) =
        start_session(r, roots, &command, &content, open_manager, &kept)?;
    Ok(LaunchedMesenProcess {
        pid: session.process.pid,
        workspace,
        session,
        staged,
        private_tmp: Some(private_tmp),
        stop: None,
    })
}

/// Why `profile` cannot be given a private session, if it cannot: a portable
/// Mesen (`settings.json` beside the program) uses the program's folder as
/// its home whatever `HOME` and `XDG_CONFIG_HOME` say, so its saves and
/// libraries would still be written beside the program.
pub fn mesen_session_refusal(profile: &MesenProfile, executable: &Path) -> Option<String> {
    let portable = executable.parent()?.join("settings.json");
    (portable.exists() || profile.config_path == portable).then(|| {
        "This Mesen is portable (its settings.json is beside the program), so it keeps its settings, saves and libraries beside the program even in a private session. EmuWiz plays NES games only in an installed Mesen, whose profile it copies into a private session: move settings.json out of the program folder (Mesen then uses ~/.config/Mesen2) and check again.".into()
    })
}

/// The person's settings as the private session's: their own choices, no
/// recent-file list, Single instance off, and every folder override off
/// (screenshots, recordings stay in the session's home) except the save and
/// save-state folders, which name the game's persistent folders in `kept`.
pub fn mesen_session_settings(mut settings: serde_json::Value, kept: &str) -> serde_json::Value {
    if let Some(object) = settings.as_object_mut() {
        object.remove("RecentFiles");
        if let Some(preferences) = object
            .get_mut("Preferences")
            .and_then(|preferences| preferences.as_object_mut())
        {
            for (key, value) in preferences.iter_mut() {
                if key.starts_with("Override") && key.ends_with("Folder") {
                    *value = serde_json::Value::Bool(false);
                }
            }
            preferences.insert("SingleInstance".into(), serde_json::Value::Bool(false));
            for (folder, override_key, path_key) in KEPT_FOLDERS {
                preferences.insert(override_key.into(), serde_json::Value::Bool(true));
                preferences.insert(path_key.into(), format!("{kept}/{folder}").into());
            }
        }
    }
    settings
}

/// Reads the bound settings again (unchanged since the offer), checks them,
/// and returns the session's copy (which must not name the game file) and
/// the person's own settings.
fn session_settings(
    profile: &MesenProfile,
    r: &MesenLaunchRequest,
    never: &[&Path],
    kept: &Path,
) -> Result<(Vec<u8>, serde_json::Value), MesenLaunchPreflightError> {
    use MesenLaunchPreflightErrorKind as K;
    let changed = || {
        err(
            K::ConfigurationChanged,
            "settings changed since authorization",
        )
    };
    let identity =
        || file(&profile.config_path).map_err(|e| err(K::ConfigurationChanged, e.detail));
    if identity()? != r.config_identity {
        return Err(changed());
    }
    let bytes = super::mesen_nes::read(
        &profile.config_path,
        crate::patch_manager::MESEN_MAX_CONFIG_BYTES as usize,
    )
    .map_err(|e| err(K::ConfigurationChanged, e))?;
    if identity()? != r.config_identity {
        return Err(changed());
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
        err(
            K::ConfigurationChanged,
            format!("Mesen settings.json is malformed: {e}"),
        )
    })?;
    super::mesen_nes::validate_mesen_settings(&value)
        .map_err(|e| err(K::ConfigurationChanged, e))?;
    let kept = kept
        .to_str()
        .filter(|kept| !kept.chars().any(char::is_control))
        .ok_or_else(|| {
            err(
                K::ConfigurationChanged,
                "EmuWiz's save folder path cannot be written into Mesen's settings",
            )
        })?;
    let copy = serde_json::to_vec_pretty(&mesen_session_settings(value.clone(), kept))
        .map_err(|e| err(K::ConfigurationChanged, e.to_string()))?;
    let names = |path: &Path| {
        let needle = path.as_os_str().as_encoded_bytes();
        !needle.is_empty() && copy.windows(needle.len()).any(|window| window == needle)
    };
    if never.iter().any(|path| names(path)) {
        return Err(err(
            K::ConfigurationChanged,
            "Mesen settings name this game file, so a private session cannot be made from them",
        ));
    }
    Ok((copy, value))
}

/// A new file only this launch writes (never through a link).
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Copies the regular files of the person's Firmware folder (bounded; links
/// and folders are skipped) into the session's.
fn copy_firmware(from: &Path, into: &Path) -> std::io::Result<()> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    if fs::symlink_metadata(from).is_ok_and(|m| m.file_type().is_symlink()) {
        return Ok(());
    }
    let entries = match fs::read_dir(from) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    let (mut count, mut total) = (0usize, 0u64);
    for entry in entries {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_FIRMWARE_FILE_BYTES {
            continue;
        }
        count += 1;
        total += metadata.len();
        if count > MAX_FIRMWARE_FILES || total > MAX_FIRMWARE_BYTES {
            return Err(std::io::Error::other(
                "the Mesen Firmware folder holds more than a private session copies",
            ));
        }
        let source = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(entry.path())?;
        if !source.metadata()?.is_file() {
            continue;
        }
        let mut bytes = Vec::new();
        source
            .take(MAX_FIRMWARE_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FIRMWARE_FILE_BYTES {
            continue;
        }
        write_new(&into.join(entry.file_name()), &bytes)?;
    }
    Ok(())
}

/// A short private temporary folder: .NET puts Mesen's single-instance socket
/// there, and a socket path is limited (see [`MESEN_MAX_TMPDIR_BYTES`]).
fn private_tmpdir() -> std::io::Result<tempfile::TempDir> {
    const PREFIX: &str = "emuwiz-mesen-";
    const RANDOM: usize = 8;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute() && dir.is_dir());
    for base in runtime.into_iter().chain([PathBuf::from("/tmp")]) {
        if base.as_os_str().len() + 1 + PREFIX.len() + RANDOM > MESEN_MAX_TMPDIR_BYTES {
            continue;
        }
        if let Ok(dir) = tempfile::Builder::new()
            .prefix(PREFIX)
            .rand_bytes(RANDOM)
            .tempdir_in(&base)
        {
            return Ok(dir);
        }
    }
    Err(std::io::Error::other(
        "no short private temporary folder could be made for Mesen",
    ))
}

/// Prepares the private session for the preflighted `command` (whose last
/// argument is `content`, the file it was checked for) and starts Mesen in it.
fn start_session(
    r: &MesenLaunchRequest,
    roots: &MesenProfileDiscoveryRoots,
    command: &PreparedProcessCommand,
    content: &Path,
    open_manager: impl FnOnce() -> Result<(SandboxManager, CleanupReport), SafeLaunchSandboxError>,
    kept: &Path,
) -> Result<(SandboxedProcess, PathBuf, tempfile::TempDir), MesenLaunchPreflightError> {
    use MesenLaunchPreflightErrorKind as K;
    let refuse = |why: String| {
        err(
            K::ContentChangedBeforeSpawn,
            format!("the private Mesen session could not be prepared: {why}"),
        )
    };
    if command.arguments.last().map(Path::new) != Some(content) {
        return Err(refuse(
            "the checked game file is not the one Mesen would get".into(),
        ));
    }
    let profile = discover_mesen_profiles(roots)
        .profiles
        .into_iter()
        .find(|p| p.profile_id == r.profile_id)
        .ok_or_else(|| err(K::ProfileNotFound, "Mesen profile was not rediscovered"))?;
    if let Some(reason) = mesen_session_refusal(&profile, &command.executable) {
        return Err(err(K::ProfileIneligible, reason));
    }
    let (settings, own_settings) =
        session_settings(&profile, r, &[content, &r.selected_content_path], kept)?;
    // The game's persistent saves (and, once, the person's own for it).
    let stem = content
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| refuse("the game file has no usable name".into()))?;
    prepare_game_saves(kept, &profile, &own_settings, stem).map_err(|e| {
        refuse(format!(
            "this game's save folder could not be prepared: {e}"
        ))
    })?;
    let suffix = content
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| refuse("the game file has no type".into()))?;
    let kind = if suffix == "fds" {
        MediaKind::Floppy
    } else {
        MediaKind::Cartridge
    };
    let plan = plan_sandbox(
        SESSION,
        &[MediaMember {
            source: content.to_path_buf(),
            role: MediaRole::PrimaryMedia,
            kind,
            suffix,
        }],
        ProfileSeed::Empty,
    )
    .map_err(|e| refuse(e.to_string()))?;
    let (manager, _) = open_manager().map_err(|e| refuse(e.to_string()))?;
    let prepared = manager.prepare(&plan).map_err(|e| refuse(e.to_string()))?;
    let home = prepared.workspace_path().join(SESSION_HOME);
    (|| -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let mut folder = fs::DirBuilder::new();
        folder.mode(0o700);
        folder.create(&home)?;
        write_new(&home.join("settings.json"), &settings)?;
        folder.create(home.join("Firmware"))?;
        copy_firmware(
            &super::mesen_nes::mesen_firmware_directory(&profile),
            &home.join("Firmware"),
        )
    })()
    .map_err(|e| refuse(e.to_string()))?;
    if r.expected_platform_id == "NES" {
        // The session's FDS BIOS must be the one checked in the profile.
        let session_profile = MesenProfile {
            configuration_path: home.clone(),
            ..profile.clone()
        };
        let copied = super::mesen_nes::inspect_mesen_nes_firmware(&session_profile, content);
        if copied.firmware_sha256 != r.expected_firmware_sha256 {
            return Err(err(
                K::FirmwareNotReady,
                "the private copy of the FDS BIOS differs from the checked one",
            ));
        }
        // Mesen reads MesenNesDB.txt from its own (the session's) folder.
        // A headerless file was accepted against the profile's database, so
        // the session gets that database and the file is checked again
        // against the very copy Mesen will load.
        if let Some(db) = super::mesen_nes_zip::mesen_nes_db_bytes(&profile).map_err(refuse)? {
            write_new(&home.join(super::mesen_nes_zip::MESEN_NES_DB_FILE), &db)
                .map_err(|e| refuse(e.to_string()))?;
        }
        if super::mesen_nes_zip::is_headerless_nes(content).map_err(refuse)? {
            super::mesen_nes_zip::check_native_staged_nes(content, &session_profile)
                .map_err(|e| err(K::ContentFormatUnsupported, e))?;
        }
    }
    let scratch = prepared
        .mappings()
        .iter()
        .find(|mapping| mapping.role == MediaRole::PrimaryMedia)
        .map(|mapping| mapping.scratch_path.clone())
        .ok_or_else(|| refuse("the private game copy is missing".into()))?;
    let mut arguments = command.arguments.clone();
    *arguments.last_mut().expect("checked above") = scratch.into_os_string();
    let private_tmp = private_tmpdir().map_err(|e| refuse(e.to_string()))?;
    let mut environment = mesen_launch_environment(
        Some(private_tmp.path().as_os_str()),
        None,
        std::env::var_os("LD_PRELOAD").as_deref(),
        system_libstdcxx(SYSTEM_LIBSTDCXX_CANDIDATES).as_deref(),
    );
    environment.retain(|(key, _)| key != "TMPDIR");
    environment.push(("TMPDIR".into(), private_tmp.path().into()));
    // SDL turns SIGTERM into a quit event Mesen ignores; without its
    // handlers Mesen ends on it (measured with 2.1.1), so Stop works.
    environment.push(("SDL_NO_SIGNAL_HANDLERS".into(), "1".into()));
    let workspace = prepared.workspace_path().to_path_buf();
    let process = prepared
        .spawn_with_environment(
            PreparedProcessCommand {
                executable: command.executable.clone(),
                arguments,
                working_directory: None,
            },
            &environment,
        )
        .map_err(|error| {
            err(
                K::ContentChangedBeforeSpawn,
                format!("Mesen could not start: {error}"),
            )
        })?;
    Ok((process, workspace, private_tmp))
}

fn is_zipped_nes(r: &MesenLaunchRequest) -> bool {
    r.expected_platform_id == "NES"
        && crate::zip_cartridge_stage::is_zipped_cartridge_request(&r.selected_content_path, "NES")
}

/// Extracts the single NES member, re-derives its identity, chooses the
/// route, builds the verified-header file when that is the route, and
/// preflights the extracted file.
fn prepare_zipped_nes(
    r: &MesenLaunchRequest,
    roots: &MesenProfileDiscoveryRoots,
    identity: &CanonicalIdentityStatus,
    catalogue: impl FnOnce() -> MesenNesCatalogueEvidence,
) -> Result<
    (
        PreparedProcessCommand,
        crate::zip_cartridge_stage::StagedCartridge,
    ),
    MesenLaunchPreflightError,
> {
    use MesenLaunchPreflightErrorKind as K;
    if !r.selected_content_path.is_absolute() {
        return Err(err(
            K::ContentPathNotAbsolute,
            "selected content must be absolute",
        ));
    }
    if file(&r.selected_content_path)? != r.content_identity {
        return Err(err(
            K::ContentChangedBeforeSpawn,
            "content changed since authorization",
        ));
    }
    match identity {
        CanonicalIdentityStatus::Resolved(x)
            if x.platform_id == "NES" && x.game_key == r.expected_game_key => {}
        CanonicalIdentityStatus::Unknown => {
            return Err(err(K::IdentityUnresolved, "identity unresolved"));
        }
        _ => {
            return Err(err(
                K::IdentityMismatch,
                "identity changed since authorization",
            ));
        }
    }
    let profile = discover_mesen_profiles(roots)
        .profiles
        .into_iter()
        .find(|p| p.profile_id == r.profile_id)
        .ok_or_else(|| err(K::ProfileNotFound, "Mesen profile was not rediscovered"))?;
    let staged = crate::zip_cartridge_stage::stage_zip_cartridge_for_launch_checked(
        &r.selected_content_path,
        "NES",
        |_| true,
    )
    .map_err(|error| {
        err(
            K::ContentFormatUnsupported,
            match error {
                crate::zip_cartridge_stage::StageZipError::Refused(why) => why,
                _ => "the game inside this archive could not be extracted".into(),
            },
        )
    })?;
    // The member itself, as extracted, must be the authorized game before
    // anything is decided or written.
    let report = crate::game_identity::inspect_catalogued_game_identity(staged.path(), Some("NES"));
    if &super::evidence_bridge::canonical_identity_from_game_report(&report).0 != identity {
        return Err(err(
            K::IdentityMismatch,
            "the game inside this archive differs from the authorized game",
        ));
    }
    let member = super::mesen_nes::read(staged.path(), super::mesen_nes_zip::MAX_STAGED_NES_BYTES)
        .map_err(|e| err(K::ContentFormatUnsupported, e))?;
    let route = if member.starts_with(b"NES\x1a") {
        MesenNesRoute::AsStored
    } else {
        let evidence = catalogue();
        let dat = evidence
            .headered_catalogue
            .as_ref()
            .map(super::mesen_nes_zip::load_headered_nes_dat)
            .transpose()
            .map_err(|e| err(K::ContentFormatUnsupported, e))?;
        let db = super::mesen_nes_zip::read_mesen_nes_db(&profile).ok();
        super::mesen_nes_zip::decide_mesen_nes_route(
            &member,
            db.as_ref(),
            dat.as_ref(),
            evidence.library_verified,
        )
        .map_err(|e| err(K::ContentFormatUnsupported, e))?
    };
    if let MesenNesRoute::VerifiedHeader {
        header,
        headered_sha256,
    } = &route
    {
        super::mesen_nes_zip::write_verified_header(
            staged.path(),
            &member,
            header,
            headered_sha256,
        )
        .map_err(|e| err(K::ContentFormatUnsupported, e))?;
    }
    let staged_request = MesenLaunchRequest {
        selected_content_path: staged.path().to_path_buf(),
        content_identity: file(staged.path())?,
        ..r.clone()
    };
    let command = preflight(&staged_request, roots, identity, Some(&route))?;
    Ok((command, staged))
}

/// Starts the preflighted command with [`mesen_launch_environment`] set on
/// the child only.
pub fn spawn_mesen(command: &PreparedProcessCommand) -> std::io::Result<WatchedProcess> {
    let environment = mesen_launch_environment(
        std::env::var_os("TMPDIR").as_deref(),
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        std::env::var_os("LD_PRELOAD").as_deref(),
        system_libstdcxx(SYSTEM_LIBSTDCXX_CANDIDATES).as_deref(),
    );
    process_spawn::spawn_watched_process_with_environment(command, &environment)
}

/// Where distributions keep the system C++ runtime, most common first.
pub const SYSTEM_LIBSTDCXX_CANDIDATES: &[&str] = &[
    "/usr/lib/x86_64-linux-gnu/libstdc++.so.6",
    "/lib/x86_64-linux-gnu/libstdc++.so.6",
    "/usr/lib64/libstdc++.so.6",
    "/usr/lib/libstdc++.so.6",
];

/// Longest temporary-folder path Mesen is given. .NET puts its
/// single-instance socket under `TMPDIR`, and a Unix socket path is limited to
/// 108 bytes; the socket's own name needs the rest.
pub const MESEN_MAX_TMPDIR_BYTES: usize = 48;

/// The system C++ runtime, if one of `candidates` is a root-owned regular
/// file that only root can change (symlinks are resolved first: distributions
/// link `libstdc++.so.6` to the versioned file). Never a user-writable file.
pub fn system_libstdcxx(candidates: &[&str]) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    candidates.iter().find_map(|candidate| {
        let real = fs::canonicalize(candidate).ok()?;
        let metadata = fs::symlink_metadata(&real).ok()?;
        (metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0).then_some(real)
    })
}

/// The environment EmuWiz adds for Mesen (child process only).
///
/// * `LD_PRELOAD` puts the system C++ runtime first. The official Linux
///   build's `MesenCore.so` carries its own copy of libstdc++ and exports it;
///   when the system copy is loaded first by something else (ICU, through
///   .NET), the two copies' locale facets mix and Mesen aborts with
///   `std::bad_cast` in a static initializer as soon as the core is loaded
///   (measured with Mesen 2.1.1 on Ubuntu 24.04; see
///   `docs/design/MESEN_NES_FDS_LAUNCH_STATUS.md`). With the system copy
///   preloaded the same build emulates normally. Only a root-owned system
///   library is ever preloaded, never a file from the profile. An existing
///   `LD_PRELOAD` is kept after it.
/// * `TMPDIR` is kept when it is short, otherwise replaced by the user's
///   runtime folder or `/tmp`, so the .NET single-instance socket path fits.
pub fn mesen_launch_environment(
    tmpdir: Option<&std::ffi::OsStr>,
    runtime_dir: Option<&std::ffi::OsStr>,
    ld_preload: Option<&std::ffi::OsStr>,
    libstdcxx: Option<&Path>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut environment = Vec::new();
    if let Some(library) = libstdcxx {
        let mut value = library.as_os_str().to_owned();
        if let Some(existing) = ld_preload.filter(|existing| !existing.is_empty()) {
            value.push(":");
            value.push(existing);
        }
        environment.push(("LD_PRELOAD".into(), value));
    }
    let fits = |dir: &std::ffi::OsStr| {
        !dir.is_empty()
            && dir.len() <= MESEN_MAX_TMPDIR_BYTES
            && Path::new(dir).is_absolute()
            && fs::metadata(dir).is_ok_and(|metadata| metadata.is_dir())
    };
    if !tmpdir.is_some_and(fits) {
        let short = runtime_dir
            .filter(|dir| fits(dir))
            .map(std::ffi::OsStr::to_owned)
            .unwrap_or_else(|| "/tmp".into());
        environment.push(("TMPDIR".into(), short));
    }
    environment
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tempfile::tempdir;
    #[cfg(unix)]
    fn exec(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut x = fs::metadata(p).unwrap().permissions();
        x.set_mode(0o755);
        fs::set_permissions(p, x).unwrap()
    }
    fn evidence(exe: &Path, version: &str) -> crate::launch::version_probe::VersionEvidence {
        use crate::launch::version_probe::{
            ExecutableStamp, VersionEvidence, VersionSource, hash_regular_file, hex,
        };
        VersionEvidence {
            executable: exe.into(),
            version: version.into(),
            sha256: hash_regular_file(exe)
                .map(|sha| hex(&sha))
                .unwrap_or_default(),
            stamp: ExecutableStamp::of_path(exe).unwrap_or(ExecutableStamp {
                device: 0,
                inode: 0,
                size: 0,
                modified_seconds: 0,
                modified_nanos: 0,
            }),
            source: VersionSource::SelfReportedEmbeddedMetadata,
        }
    }
    #[test]
    fn the_launch_environment_preloads_only_a_root_owned_system_runtime_and_shortens_tmpdir() {
        use std::ffi::OsStr;
        let dir = tempdir().unwrap();
        // A user-owned file is never preloaded, even if it is the only one.
        let own = dir.path().join("libstdc++.so.6");
        fs::write(&own, b"x").unwrap();
        assert_eq!(system_libstdcxx(&[own.to_str().unwrap()]), None);
        assert_eq!(system_libstdcxx(&["/nonexistent/libstdc++.so.6"]), None);
        let lib = Path::new("/usr/lib/x86_64-linux-gnu/libstdc++.so.6.0.33");
        let env = |tmp: Option<&str>, run: Option<&str>, pre: Option<&str>| {
            mesen_launch_environment(
                tmp.map(OsStr::new),
                run.map(OsStr::new),
                pre.map(OsStr::new),
                Some(lib),
            )
        };
        let value = |e: &[(std::ffi::OsString, std::ffi::OsString)], k: &str| {
            e.iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.to_string_lossy().into_owned())
        };
        // Short existing TMPDIR is kept (not overridden).
        let e = env(Some("/tmp"), None, None);
        assert_eq!(value(&e, "TMPDIR"), None);
        assert_eq!(value(&e, "LD_PRELOAD").as_deref(), lib.to_str());
        // An existing preload is kept after the system runtime.
        let e = env(Some("/tmp"), None, Some("/usr/lib/libfoo.so"));
        assert_eq!(
            value(&e, "LD_PRELOAD").unwrap(),
            format!("{}:/usr/lib/libfoo.so", lib.display())
        );
        // A long TMPDIR is replaced by the runtime folder if short, else /tmp.
        let long = dir.path().join("a".repeat(80));
        fs::create_dir(&long).unwrap();
        let long = long.to_str().unwrap();
        assert_eq!(
            value(&env(Some(long), Some("/tmp"), None), "TMPDIR").as_deref(),
            Some("/tmp")
        );
        assert_eq!(
            value(&env(Some(long), Some(long), None), "TMPDIR").as_deref(),
            Some("/tmp")
        );
        assert_eq!(
            value(&env(None, None, None), "TMPDIR").as_deref(),
            Some("/tmp")
        );
        // Without a system runtime nothing is preloaded.
        let e = mesen_launch_environment(Some(OsStr::new("/tmp")), None, None, None);
        assert!(e.is_empty());
    }

    #[test]
    fn this_host_has_a_root_owned_system_runtime_to_preload() {
        // Skipped where none of the usual locations exists.
        if SYSTEM_LIBSTDCXX_CANDIDATES
            .iter()
            .all(|c| !Path::new(c).exists())
        {
            return;
        }
        let found = system_libstdcxx(SYSTEM_LIBSTDCXX_CANDIDATES).unwrap();
        assert!(found.is_absolute() && found.to_string_lossy().contains("libstdc++"));
    }

    /// A non-portable Mesen layout (settings in `<xdg>/Mesen2`, the program
    /// elsewhere) with a stand-in program, a cartridge, and a sandbox root.
    struct SessionLab {
        _dir: tempfile::TempDir,
        root: PathBuf,
        profile: PathBuf,
        exe: PathBuf,
        rom: PathBuf,
        sandbox: PathBuf,
        roots: MesenProfileDiscoveryRoots,
    }

    fn session_lab(settings: &str, program: &str) -> SessionLab {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let profile = root.join("config/Mesen2");
        fs::create_dir_all(profile.join("Firmware")).unwrap();
        fs::write(profile.join("settings.json"), settings).unwrap();
        fs::write(profile.join("Firmware/disksys.rom"), vec![7u8; 8192]).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("sandbox")).unwrap();
        let exe = root.join("bin/Mesen");
        fs::write(
            &exe,
            format!(
                "#!/bin/sh\n{}\n",
                program.replace("{root}", root.to_str().unwrap())
            ),
        )
        .unwrap();
        exec(&exe);
        let rom = root.join("Game (Europe).nes");
        let mut bytes = vec![0; 16 + 16384];
        bytes[..4].copy_from_slice(b"NES\x1a");
        bytes[4] = 1;
        fs::write(&rom, &bytes).unwrap();
        let roots = MesenProfileDiscoveryRoots {
            home: root.clone(),
            xdg_config_home: root.join("config"),
            explicit_configuration_roots: vec![profile.clone()],
            explicit_executables: vec![exe.clone()],
            known_version_outputs: BTreeMap::from([(exe.clone(), "Mesen v2.1.1".into())]),
        };
        SessionLab {
            _dir: dir,
            sandbox: root.join("sandbox"),
            root,
            profile,
            exe,
            rom,
            roots,
        }
    }

    impl SessionLab {
        fn request(&self) -> (MesenLaunchRequest, CanonicalIdentityStatus) {
            let meta = |p: &Path| CapturedFileIdentity::capture(&fs::symlink_metadata(p).unwrap());
            let identity = super::super::evidence_bridge::canonical_identity_from_game_report(
                &crate::game_identity::inspect_catalogued_game_identity(&self.rom, Some("NES")),
            )
            .0;
            let CanonicalIdentityStatus::Resolved(resolved) = &identity else {
                panic!("synthetic identity");
            };
            let request = MesenLaunchRequest {
                selected_content_path: self.rom.clone(),
                expected_platform_id: "NES".into(),
                expected_game_key: resolved.game_key.clone(),
                profile_id: format!("mesen:{}", self.profile.display()),
                expected_executable: self.exe.clone(),
                content_identity: meta(&self.rom),
                executable_identity: meta(&self.exe),
                config_identity: meta(&self.profile.join("settings.json")),
                expected_firmware_sha256: None,
                version_evidence: evidence(&self.exe, "2.1.1"),
            };
            (request, identity)
        }

        fn launch(&self) -> Result<LaunchedMesenProcess, MesenLaunchPreflightError> {
            let (request, identity) = self.request();
            launch_mesen_with(
                &request,
                &self.roots,
                &identity,
                MesenNesCatalogueEvidence::default,
                || SandboxManager::open(&self.sandbox),
                &self.root.join("kept"),
            )
        }

        /// Every file under the person's profile, with its bytes.
        fn profile_files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
            fn walk(dir: &Path, into: &mut BTreeMap<PathBuf, Vec<u8>>) {
                for entry in fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        walk(&path, into);
                    } else {
                        into.insert(path.clone(), fs::read(&path).unwrap());
                    }
                }
            }
            let mut files = BTreeMap::new();
            walk(&self.profile, &mut files);
            files
        }
    }

    fn wait_for(process: &mut LaunchedMesenProcess) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while process.poll().is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in never exited"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    const RICH_SETTINGS: &str = r#"{
        "Version": "2.1.1",
        "Preferences": {"SingleInstance": false, "OverrideSaveDataFolder": true,
            "SaveDataFolder": "/elsewhere/saves", "OverrideSaveStateFolder": true,
            "SaveStateFolder": "/elsewhere/states", "OverrideScreenshotFolder": true,
            "ScreenshotFolder": "/elsewhere/shots", "AutomaticallyCheckForUpdates": false},
        "Video": {"VideoScale": 3},
        "RecentFiles": {"Items": [{"RomFile": "/elsewhere/Other Game.nes"}]}
    }"#;

    /// #773 review R5: Play gives Mesen a private copy of the game and a
    /// private home made from a reviewed copy of the person's settings and
    /// Firmware folder; whatever Mesen writes there never reaches the
    /// person's profile, and the session is removed after Mesen exits.
    #[test]
    fn mesen_plays_a_private_copy_and_never_writes_the_persons_profile() {
        let lab = session_lab(
            RICH_SETTINGS,
            r#"for last; do :; done
{ printf '%s\n' "$last" "$HOME" "$XDG_CONFIG_HOME" "$TMPDIR" "$SDL_NO_SIGNAL_HANDLERS" "$PWD"; } > '{root}/given'
cp "$XDG_CONFIG_HOME/Mesen2/settings.json" '{root}/seen-settings.json'
ls "$XDG_CONFIG_HOME/Mesen2/Firmware" > '{root}/seen-firmware'
[ -d "$TMPDIR" ] && printf yes > '{root}/tmp-existed'
mkdir -p "$XDG_CONFIG_HOME/Mesen2/Saves" && printf save > "$XDG_CONFIG_HOME/Mesen2/Saves/game.sav"
printf extracted > "$XDG_CONFIG_HOME/Mesen2/MesenCore.so"
printf ' written' >> "$XDG_CONFIG_HOME/Mesen2/settings.json"
printf changed >> "$last""#,
        );
        let profile_before = lab.profile_files();
        let rom_before = fs::read(&lab.rom).unwrap();
        let mut process = lab.launch().expect("starts in a private session");
        let workspace = process.workspace.clone();
        wait_for(&mut process);
        assert!(
            process
                .exit_report()
                .unwrap()
                .status
                .as_ref()
                .unwrap()
                .success(),
            "{:?}",
            String::from_utf8_lossy(&process.exit_report().unwrap().stderr)
        );
        let given = fs::read_to_string(lab.root.join("given")).unwrap();
        let given: Vec<&str> = given.lines().collect();
        assert_eq!(given.len(), 6, "{given:?}");
        let (content, home, config, tmp, sdl, cwd) =
            (given[0], given[1], given[2], given[3], given[4], given[5]);
        assert_ne!(
            Path::new(content),
            lab.rom.as_path(),
            "the original game path"
        );
        assert!(Path::new(content).starts_with(&workspace), "{content}");
        assert!(content.ends_with(".nes"), "{content}");
        assert!(Path::new(home).starts_with(&workspace), "{home}");
        assert_eq!(Path::new(config), workspace.join("config"));
        assert!(Path::new(cwd).starts_with(&workspace), "{cwd}");
        assert!(tmp.len() <= MESEN_MAX_TMPDIR_BYTES, "{tmp}");
        assert!(!Path::new(tmp).starts_with(&workspace) && !Path::new(tmp).starts_with(&lab.root));
        assert_eq!(
            fs::read_to_string(lab.root.join("tmp-existed")).unwrap(),
            "yes"
        );
        assert!(
            !Path::new(tmp).exists(),
            "the private TMPDIR goes after the exit"
        );
        assert_eq!(sdl, "1");
        let seen: serde_json::Value =
            serde_json::from_slice(&fs::read(lab.root.join("seen-settings.json")).unwrap())
                .unwrap();
        assert_eq!(seen["Preferences"]["SingleInstance"], false);
        // Saves and states go to the game's persistent folder; nothing else
        // leaves the session (the person's own overrides are not used).
        let (request, _) = lab.request();
        let kept = mesen_game_saves(&lab.root.join("kept"), &request.expected_game_key);
        assert_eq!(seen["Preferences"]["OverrideSaveDataFolder"], true);
        assert_eq!(
            seen["Preferences"]["SaveDataFolder"],
            kept.join("Saves").to_str().unwrap()
        );
        assert_eq!(seen["Preferences"]["OverrideSaveStateFolder"], true);
        assert_eq!(
            seen["Preferences"]["SaveStateFolder"],
            kept.join("SaveStates").to_str().unwrap()
        );
        assert_eq!(seen["Preferences"]["OverrideScreenshotFolder"], false);
        assert_eq!(seen["Preferences"]["AutomaticallyCheckForUpdates"], false);
        assert_eq!(
            seen["Video"]["VideoScale"], 3,
            "the person's own choices are kept"
        );
        assert!(seen.get("RecentFiles").is_none());
        assert_eq!(
            fs::read_to_string(lab.root.join("seen-firmware")).unwrap(),
            "disksys.rom\n"
        );
        assert_eq!(
            lab.profile_files(),
            profile_before,
            "the person's profile changed"
        );
        assert_eq!(
            fs::read(&lab.rom).unwrap(),
            rom_before,
            "the original game changed"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while process.cleanup_outcome()
            == crate::launch::safe_launch_sandbox::CleanupOutcome::Running
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the session was never cleaned up"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            process.cleanup_outcome(),
            crate::launch::safe_launch_sandbox::CleanupOutcome::Removed
        );
        assert!(!workspace.exists());
    }

    /// #773 delta review blocker (owner decision): battery saves and save
    /// states persist between launches. The session's configuration is
    /// temporary, but Mesen writes the game's saves into its persistent
    /// per-game folder; the person's own save for the game is copied in once
    /// (their profile is only read) and never replaces a save already kept.
    #[test]
    fn battery_saves_and_states_persist_between_launches_and_are_never_replaced() {
        let lab = session_lab(
            r#"{"Preferences":{"SingleInstance":false}}"#,
            r#"S="$XDG_CONFIG_HOME/Mesen2/settings.json"
SAVES=$(sed -n 's/.*"SaveDataFolder": "\(.*\)".*/\1/p' "$S")
STATES=$(sed -n 's/.*"SaveStateFolder": "\(.*\)".*/\1/p' "$S")
n=$(cat '{root}/round')
cat "$SAVES/primary-00.sav" > '{root}/seen-save-'$n
cat "$STATES/primary-00_1.mss" > '{root}/seen-state-'$n 2>/dev/null
printf "level $n" > "$SAVES/primary-00.sav"
[ "$n" = 1 ] && printf 'state one' > "$STATES/primary-00_1.mss"
exit 0"#,
        );
        // The person's own Mesen already has a battery save for this game
        // (named after its file), and one for another game.
        fs::create_dir_all(lab.profile.join("Saves")).unwrap();
        fs::write(lab.profile.join("Saves/Game (Europe).sav"), "old progress").unwrap();
        fs::write(
            lab.profile.join("Saves/Game (Europe) 2.sav"),
            "another game",
        )
        .unwrap();
        let profile_before = lab.profile_files();
        let launch = |round: &str| {
            fs::write(lab.root.join("round"), round).unwrap();
            let mut process = lab.launch().expect("starts");
            wait_for(&mut process);
            assert!(
                process
                    .exit_report()
                    .unwrap()
                    .status
                    .as_ref()
                    .unwrap()
                    .success(),
                "{}",
                String::from_utf8_lossy(&process.exit_report().unwrap().stderr)
            );
        };
        launch("1");
        assert_eq!(
            fs::read_to_string(lab.root.join("seen-save-1")).unwrap(),
            "old progress",
            "the person's own save carried over"
        );
        launch("2");
        assert_eq!(
            fs::read_to_string(lab.root.join("seen-save-2")).unwrap(),
            "level 1",
            "the battery save persisted between launches"
        );
        assert_eq!(
            fs::read_to_string(lab.root.join("seen-state-2")).unwrap(),
            "state one",
            "the save state persisted between launches"
        );
        let (request, _) = lab.request();
        let kept = mesen_game_saves(&lab.root.join("kept"), &request.expected_game_key);
        assert_eq!(
            fs::read_to_string(kept.join("Saves/primary-00.sav")).unwrap(),
            "level 2",
            "the copy-in never replaced the kept save"
        );
        assert!(
            !kept.join("Saves/primary-00 2.sav").exists(),
            "another game's save"
        );
        assert_eq!(
            lab.profile_files(),
            profile_before,
            "the person's profile changed"
        );
    }

    /// #773 review R5: Stop ends the Mesen EmuWiz started (one SIGTERM through
    /// its owned handle), and asking again changes nothing.
    #[test]
    fn stop_ends_the_mesen_emuwiz_started() {
        let lab = session_lab(
            r#"{"Preferences":{"SingleInstance":false}}"#,
            "exec sleep 30",
        );
        let mut process = lab.launch().expect("starts");
        assert!(process.is_running());
        assert_eq!(process.stop_outcome(), None);
        let first = process.request_stop();
        assert!(
            matches!(
                first,
                GracefulStopOutcome::ExitedAfterRequest | GracefulStopOutcome::StillRunning { .. }
            ),
            "{first:?}"
        );
        wait_for(&mut process);
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            process
                .exit_report()
                .unwrap()
                .status
                .as_ref()
                .unwrap()
                .signal(),
            Some(libc::SIGTERM)
        );
        assert_eq!(process.request_stop(), first);
        assert_eq!(process.stop_outcome(), Some(first));
    }

    /// A portable Mesen keeps everything beside its program whatever HOME
    /// says, so it is not given a session, and nothing starts.
    #[test]
    fn a_portable_mesen_is_refused_a_private_session() {
        let lab = session_lab(
            r#"{"Preferences":{"SingleInstance":false}}"#,
            "printf started > '{root}/given'",
        );
        let portable = lab.exe.parent().unwrap().join("settings.json");
        fs::copy(lab.profile.join("settings.json"), &portable).unwrap();
        let profile = discover_mesen_profiles(&lab.roots)
            .profiles
            .into_iter()
            .find(|p| p.config_path == portable)
            .expect("the portable profile");
        assert!(mesen_session_refusal(&profile, &lab.exe).is_some_and(|r| r.contains("portable")));
        let (request, identity) = lab.request();
        let request = MesenLaunchRequest {
            profile_id: profile.profile_id.clone(),
            config_identity: CapturedFileIdentity::capture(
                &fs::symlink_metadata(&portable).unwrap(),
            ),
            ..request
        };
        let refused = launch_mesen_with(
            &request,
            &lab.roots,
            &identity,
            MesenNesCatalogueEvidence::default,
            || SandboxManager::open(&lab.sandbox),
            &lab.root.join("kept"),
        )
        .err()
        .expect("refused");
        assert_eq!(
            refused.kind,
            MesenLaunchPreflightErrorKind::ProfileIneligible
        );
        assert!(refused.detail.contains("portable"), "{}", refused.detail);
        assert!(!lab.root.join("given").exists(), "Mesen started");
        let installed = discover_mesen_profiles(&lab.roots)
            .profiles
            .into_iter()
            .find(|p| p.configuration_path == lab.profile)
            .unwrap();
        fs::remove_file(&portable).unwrap();
        assert_eq!(mesen_session_refusal(&installed, &lab.exe), None);
    }

    /// Settings that name the game file cannot become a session's settings
    /// (the shared sandbox never lets an original path reach the emulator).
    #[test]
    fn settings_that_name_the_game_file_refuse_the_session() {
        let lab = session_lab("{}", "printf started > '{root}/given'");
        fs::write(
            lab.profile.join("settings.json"),
            format!(
                r#"{{"Preferences":{{"SingleInstance":false}},"Debug":{{"LastRom":"{}"}}}}"#,
                lab.rom.display()
            ),
        )
        .unwrap();
        let refused = lab.launch().err().expect("refused");
        assert_eq!(
            refused.kind,
            MesenLaunchPreflightErrorKind::ConfigurationChanged
        );
        assert!(
            refused.detail.contains("name this game file"),
            "{}",
            refused.detail
        );
        assert!(!lab.root.join("given").exists());
    }

    #[test]
    fn missing_or_stale_executable_is_refused() {
        let d = tempdir().unwrap();
        let root = d.path().join("none/Mesen2");
        fs::create_dir_all(&root).unwrap();
        let cfg = root.join("settings.json");
        fs::write(&cfg, br#"{"Preferences":{"SingleInstance":false}}"#).unwrap();
        let rom = d.path().join("game.nes");
        let mut bytes = vec![0; 16 + 16384];
        bytes[..4].copy_from_slice(b"NES\x1a");
        bytes[4] = 1;
        fs::write(&rom, &bytes).unwrap();
        let exe = d.path().join("Mesen");
        fs::write(&exe, b"x").unwrap();
        #[cfg(unix)]
        exec(&exe);
        let meta = |p: &Path| CapturedFileIdentity::capture(&fs::symlink_metadata(p).unwrap());
        let roots = MesenProfileDiscoveryRoots {
            home: d.path().into(),
            xdg_config_home: d.path().join("none"),
            explicit_configuration_roots: vec![root.clone()],
            explicit_executables: vec![exe.clone()],
            known_version_outputs: BTreeMap::from([(exe.clone(), "Mesen v2.1.1".into())]),
        };
        let r = MesenLaunchRequest {
            selected_content_path: rom.clone(),
            expected_platform_id: "NES".into(),
            expected_game_key:
                match super::super::evidence_bridge::canonical_identity_from_game_report(
                    &crate::game_identity::inspect_catalogued_game_identity(&rom, Some("NES")),
                )
                .0
                {
                    CanonicalIdentityStatus::Resolved(i) => i.game_key,
                    _ => panic!("synthetic identity"),
                },
            profile_id: format!("mesen:{}", root.display()),
            expected_executable: exe.clone(),
            content_identity: meta(&rom),
            executable_identity: meta(&exe),
            config_identity: meta(&cfg),
            expected_firmware_sha256: None,
            version_evidence: evidence(&exe, "2.1.1"),
        };
        let id = CanonicalIdentityStatus::Resolved(crate::launch::planning::ResolvedIdentity {
            platform_id: "NES".into(),
            game_key: r.expected_game_key.clone(),
        });
        assert!(preflight_mesen_launch(&r, &roots, &id).is_ok());
        // Version evidence that is not Mesen 2, names another file, or does
        // not hash to the bytes about to run is refused at click time.
        for bad in [
            evidence(&exe, "1.9.0"),
            evidence(&d.path().join("other/Mesen"), "2.1.1"),
            crate::launch::version_probe::VersionEvidence {
                sha256: "00".repeat(32),
                ..evidence(&exe, "2.1.1")
            },
        ] {
            let request = MesenLaunchRequest {
                version_evidence: bad,
                ..r.clone()
            };
            assert_eq!(
                preflight_mesen_launch(&request, &roots, &id)
                    .unwrap_err()
                    .kind,
                MesenLaunchPreflightErrorKind::UnsupportedExecutable
            );
        }
        // Settings changed to a forwarding profile since authorization.
        fs::write(&cfg, br#"{"Preferences":{"SingleInstance":true}}"#).unwrap();
        assert_eq!(
            preflight_mesen_launch(&r, &roots, &id).unwrap_err().kind,
            MesenLaunchPreflightErrorKind::ConfigurationChanged
        );
        fs::write(&cfg, br#"{"Preferences":{"SingleInstance":false}}"#).unwrap();
        let r = MesenLaunchRequest {
            config_identity: meta(&cfg),
            ..r
        };
        assert!(preflight_mesen_launch(&r, &roots, &id).is_ok());
        // The program replaced after Play was offered.
        fs::write(&exe, b"yy").unwrap();
        assert_eq!(
            preflight_mesen_launch(&r, &roots, &id).unwrap_err().kind,
            MesenLaunchPreflightErrorKind::BindingDrift
        );
        fs::remove_file(&exe).unwrap();
        assert_eq!(
            preflight_mesen_launch(&r, &roots, &id).unwrap_err().kind,
            MesenLaunchPreflightErrorKind::ProfileIneligible
        );
    }
    #[test]
    fn valid_fds_cannot_bypass_firmware_or_executable_contracts() {
        let d = tempdir().unwrap();
        let root = d.path().join("profile");
        fs::create_dir(&root).unwrap();
        let cfg = root.join("settings.json");
        fs::write(&cfg, br#"{"Preferences":{"SingleInstance":false}}"#).unwrap();
        let exe = root.join("Mesen");
        fs::write(&exe, b"fixture only - never executed").unwrap();
        #[cfg(unix)]
        exec(&exe);
        let rom = d.path().join("game.fds");
        let mut side = vec![0; 65500];
        side[0] = 1;
        side[1..15].copy_from_slice(b"*NINTENDO-HVC*");
        side[0x10..0x14].copy_from_slice(b"TST ");
        side[56] = 2;
        side[57] = 1;
        side[58] = 3;
        side[60] = 1;
        side[61..69].copy_from_slice(b"TEST    ");
        side[69..71].copy_from_slice(&0x8000_u16.to_le_bytes());
        side[71..73].copy_from_slice(&4_u16.to_le_bytes());
        side[75] = 4;
        fs::write(&rom, side).unwrap();
        assert!(super::super::mesen_nes::validate_mesen_nes_media(&rom).is_ok());
        let identity = super::super::evidence_bridge::canonical_identity_from_game_report(
            &crate::game_identity::inspect_catalogued_game_identity(&rom, Some("NES")),
        )
        .0;
        let CanonicalIdentityStatus::Resolved(resolved) = &identity else {
            panic!("fixture identity")
        };
        let meta = |p: &Path| CapturedFileIdentity::capture(&fs::symlink_metadata(p).unwrap());
        let roots = MesenProfileDiscoveryRoots {
            home: d.path().into(),
            xdg_config_home: d.path().join("config"),
            explicit_configuration_roots: vec![root.clone()],
            explicit_executables: vec![exe.clone()],
            known_version_outputs: BTreeMap::from([(exe.clone(), "Mesen v2.1.1".into())]),
        };
        let request = MesenLaunchRequest {
            selected_content_path: rom.clone(),
            expected_platform_id: "NES".into(),
            expected_game_key: resolved.game_key.clone(),
            profile_id: format!("mesen:{}", root.display()),
            expected_executable: exe,
            content_identity: meta(&rom),
            executable_identity: meta(&root.join("Mesen")),
            config_identity: meta(&cfg),
            expected_firmware_sha256: None,
            version_evidence: evidence(&root.join("Mesen"), "2.1.1"),
        };
        assert_eq!(
            preflight_mesen_launch(&request, &roots, &identity)
                .unwrap_err()
                .kind,
            MesenLaunchPreflightErrorKind::FirmwareNotReady
        );
        fs::create_dir(root.join("Firmware")).unwrap();
        fs::write(root.join("Firmware/disksys.rom"), vec![0; 8192]).unwrap();
        assert_eq!(
            preflight_mesen_launch(&request, &roots, &identity)
                .unwrap_err()
                .kind,
            MesenLaunchPreflightErrorKind::FirmwareNotReady
        );
        let mut no_version = roots.clone();
        no_version.known_version_outputs.clear();
        assert_eq!(
            preflight_mesen_launch(&request, &no_version, &identity)
                .unwrap_err()
                .kind,
            MesenLaunchPreflightErrorKind::UnsupportedExecutable
        );
        let mut bytes = fs::read(&rom).unwrap();
        bytes[76] = 1;
        fs::write(&rom, bytes).unwrap();
        let updated = MesenLaunchRequest {
            content_identity: meta(&rom),
            ..request
        };
        assert_eq!(
            preflight_mesen_launch(&updated, &roots, &identity)
                .unwrap_err()
                .kind,
            MesenLaunchPreflightErrorKind::IdentityMismatch
        );
    }
}
