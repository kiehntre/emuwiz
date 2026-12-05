//! Fresh Mesen preflight: re-discovers the profile and revalidates both exact
//! files immediately before `Command::new`, without a shell. The child gets
//! only the environment additions in [`mesen_launch_environment`].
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
    self, CapturedFileIdentity, PreparedProcessCommand, WatchedProcess,
};
use crate::patch_manager::{
    MesenProfileDiscoveryRoots, discover_mesen_profiles, resolve_mesen_native_launch_binding,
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
/// A started Mesen, with the private extracted copy of a zipped NES game it
/// was given. Never signalled by EmuWiz (Mesen ignores SIGTERM anyway): the
/// person closes Mesen. The copy is removed only after [`Self::poll`] has
/// seen the process exit; dropped while Mesen still runs, the copy is kept.
pub struct LaunchedMesenProcess {
    /// Diagnostic only.
    pub pid: u32,
    watched: WatchedProcess,
    staged: Option<crate::zip_cartridge_stage::StagedCartridge>,
}

impl Drop for LaunchedMesenProcess {
    fn drop(&mut self) {
        // Never delete the copy while Mesen may still be reading it.
        if self.watched.is_running()
            && let Some(staged) = self.staged.take()
        {
            staged.keep();
        }
    }
}

impl LaunchedMesenProcess {
    /// Non-blocking; safe every frame. Once the exit is seen, the extracted
    /// copy (if any) is removed.
    pub fn poll(&mut self) -> Option<&process_spawn::ProcessExitReport> {
        if self.watched.poll().is_some() {
            self.staged = None;
        }
        self.watched.poll()
    }

    pub fn is_running(&self) -> bool {
        self.watched.is_running()
    }

    pub fn exit_report(&self) -> Option<&process_spawn::ProcessExitReport> {
        self.watched.exit_report()
    }

    /// The extracted file Mesen was given, while it is kept.
    pub fn staged_path(&self) -> Option<&Path> {
        self.staged.as_ref().map(|staged| staged.path())
    }
}

/// Every check, then Mesen. A zipped NES cartridge is first extracted to a
/// private folder and prepared by its route ([`super::mesen_nes_zip`]);
/// `catalogue` is asked only for a headerless member. Any other content is
/// preflighted exactly as [`preflight_mesen_launch`] does.
pub fn preflight_and_launch_mesen(
    r: &MesenLaunchRequest,
    roots: &MesenProfileDiscoveryRoots,
    identity: &CanonicalIdentityStatus,
    catalogue: impl FnOnce() -> MesenNesCatalogueEvidence,
) -> Result<LaunchedMesenProcess, MesenLaunchPreflightError> {
    let (command, staged) = if is_zipped_nes(r) {
        let (command, staged) = prepare_zipped_nes(r, roots, identity, catalogue)?;
        (command, Some(staged))
    } else {
        (preflight_mesen_launch(r, roots, identity)?, None)
    };
    let watched = spawn_mesen(&command).map_err(|error| {
        err(
            MesenLaunchPreflightErrorKind::ContentChangedBeforeSpawn,
            format!("Mesen could not start: {error}"),
        )
    })?;
    Ok(LaunchedMesenProcess {
        pid: watched.pid,
        watched,
        staged,
    })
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
