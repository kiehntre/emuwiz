//! The user's own native Caprice32 (Amstrad CPC) launch setup, and the one
//! launch path built on it.
//!
//! [`super::caprice32`] plans a disposable session from an explicit profile
//! but owns no settings. This module is that owner: a small EmuWiz file
//! holding what the user chose (the Caprice32 program, the CPC model, the
//! acceptance of the exact system ROM bytes in `<program folder>/rom/`, and
//! the temporary-session acknowledgement), plus the EmuWiz-owned isolated
//! config seed. Nothing is inferred: a model and both consents are only ever
//! what the user selected, and accepting the ROMs records their SHA-256 so a
//! later replacement is refused rather than silently accepted.
//!
//! Identity is never decided here. A launch needs a catalogue-verified
//! Amstrad CPC identity for the exact bytes of the selected file, supplied by
//! the caller at click time ([`VerifiedCpcIdentity`]). A DSK/CDT suffix or
//! header, a folder name and RetroArch's launch-only `unverified:` key are
//! never identity.
//!
//! The user's own Caprice32 configuration (`cap32.cfg` beside the program, in
//! XDG or HOME) is never read or written. Original game and firmware files are
//! only ever opened read-only.

#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::identity_source::model::LocalEvidenceStrength;

use super::caprice32::{
    ADAPTER_ID, Caprice32Autostart, Caprice32Error, Caprice32Machine, Caprice32Media,
    Caprice32MediaFormat, Caprice32Profile, DISPOSABLE_SESSION_WARNING, FirmwareBinding,
    PLATFORM_ID, discover_executables, isolated_config_seed, plan_caprice32,
};
use super::native_support::{ExecutableRefusal, SymlinkedExecutable, executable_identity};
use super::planning::{CanonicalIdentityStatus, ResolvedIdentity, StandaloneProfileInput};
use super::process_spawn::{CapturedFileIdentity, open_regular_file_nonblocking};
use super::readiness::FirmwareReadiness;
use super::safe_launch_sandbox::{
    CleanupReport, SafeLaunchSandboxError, SandboxManager, SandboxedProcess,
};
use super::unverified_media::UNVERIFIED_KEY_PREFIX;
use crate::dat::tosec_disk_identity::{TosecDiskLaunchIdentity, TosecDiskPlatform};

/// Leaf under the EmuWiz config directory.
pub const SETUP_FILE: &str = "caprice32_setup.json";
/// Leaf directory under the EmuWiz data directory holding the config seeds.
pub const SEED_DIRECTORY: &str = "caprice32";
const SETUP_VERSION: u32 = 1;
const MAX_SETUP_BYTES: u64 = 64 * 1024;
/// Largest DSK/CDT [`super::caprice32`] accepts.
const MAX_MEDIA_BYTES: u64 = 32 * 1024 * 1024;

/// One system ROM exactly as the user accepted it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedRom {
    pub path: PathBuf,
    /// Lower-case hex SHA-256 of the file when it was accepted.
    pub sha256: String,
    pub size: u64,
}

/// Everything the user chose. Every field starts unset: a model and both
/// consents are never defaulted on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Caprice32Setup {
    #[serde(default)]
    pub version: u32,
    /// An explicitly selected program. `None` uses the single eligible
    /// `caprice32`/`cap32` found on `PATH`, and refuses to pick between
    /// several. A `PATH` symlink is never followed by itself.
    #[serde(default)]
    pub executable: Option<PathBuf>,
    #[serde(default)]
    pub machine: Option<Caprice32Machine>,
    /// The system ROM bytes the user accepted as present but unverified.
    /// Empty means not accepted. Valid only while the ROMs the chosen model
    /// loads are exactly these files and bytes.
    #[serde(default)]
    pub accepted_roms: Vec<AcceptedRom>,
    #[serde(default)]
    pub disposable_session_acknowledged: bool,
}

/// Where the setup and seeds live. Tests supply scratch paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caprice32Paths {
    pub setup_file: PathBuf,
    pub seed_directory: PathBuf,
}

impl Caprice32Paths {
    pub fn from_environment() -> Result<Self, String> {
        Ok(Self {
            setup_file: crate::app_dirs::config_path(SETUP_FILE).map_err(|e| e.to_string())?,
            // The data folder itself may legitimately be reached through a
            // link (a relocated XDG data home). Resolve that once here; the
            // seed folder below it must then be a real directory.
            seed_directory: resolved_existing_prefix(
                &crate::app_dirs::data_dir().map_err(|e| e.to_string())?,
            )
            .join(SEED_DIRECTORY),
        })
    }
}

/// `path` with its longest existing prefix resolved to the real location.
fn resolved_existing_prefix(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(ancestor) {
            return match path.strip_prefix(ancestor) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            };
        }
    }
    path.to_owned()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// An absolute path with no symlink, `.` or `..` anywhere in it.
fn is_canonical(path: &Path) -> bool {
    path.is_absolute() && std::fs::canonicalize(path).ok().as_deref() == Some(path)
}

/// Reads at most `limit` bytes of one regular file through a single
/// non-blocking descriptor, and proves the path still names that file.
fn read_bound_file(path: &Path, limit: u64) -> Result<(Vec<u8>, CapturedFileIdentity), String> {
    if !is_canonical(path) {
        return Err(format!(
            "{} is missing, or its path is not absolute or passes through a symbolic link",
            path.display()
        ));
    }
    let file = open_regular_file_nonblocking(path)
        .map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
    let identity = CapturedFileIdentity::capture(&file.metadata().map_err(|e| e.to_string())?);
    if identity.size > limit {
        return Err(format!("{} is larger than expected", path.display()));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
    let after = std::fs::symlink_metadata(path)
        .map(|metadata| CapturedFileIdentity::capture(&metadata))
        .map_err(|error| error.to_string())?;
    if after != identity || bytes.len() as u64 != identity.size {
        return Err(format!("{} changed while it was read", path.display()));
    }
    Ok((bytes, identity))
}

pub fn load_setup(path: &Path) -> Result<Caprice32Setup, String> {
    let file = match open_regular_file_nonblocking(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Caprice32Setup::default());
        }
        Err(error) => return Err(format!("Caprice32 setup cannot be read: {error}")),
    };
    let mut bytes = Vec::new();
    file.take(MAX_SETUP_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Caprice32 setup cannot be read: {error}"))?;
    if bytes.len() as u64 > MAX_SETUP_BYTES {
        return Err("Caprice32 setup is too large to be a setup file.".into());
    }
    let setup: Caprice32Setup = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Caprice32 setup is not valid: {error}"))?;
    if setup.version > SETUP_VERSION {
        return Err("Caprice32 setup was written by a newer EmuWiz.".into());
    }
    Ok(setup)
}

/// Writes `bytes` to `path` through a private temporary file in the same
/// directory. Refuses to replace anything that is not a regular file.
fn write_owned_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!("{} is not a regular file", path.display()));
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error.to_string());
        }
        _ => {}
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    temp.write_all(bytes).map_err(|error| error.to_string())?;
    temp.as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    temp.persist(path).map_err(|error| error.to_string())?;
    Ok(())
}

pub fn save_setup(path: &Path, setup: &Caprice32Setup) -> Result<(), String> {
    let mut setup = setup.clone();
    setup.version = SETUP_VERSION;
    let bytes = serde_json::to_vec_pretty(&setup).map_err(|error| error.to_string())?;
    write_owned_file(path, &bytes)
        .map_err(|error| format!("Caprice32 setup was not saved: {error}"))
}

fn seed_file_name(machine: Caprice32Machine) -> &'static str {
    match machine {
        Caprice32Machine::Cpc464 => "isolated-v2-cpc464.cfg",
        Caprice32Machine::Cpc664 => "isolated-v2-cpc664.cfg",
        Caprice32Machine::Cpc6128 => "isolated-v2-cpc6128.cfg",
    }
}

/// The EmuWiz-owned isolated config seed for this model, created or repaired
/// so that it is exactly [`isolated_config_seed`]. This is the only file a
/// launch writes outside the scratch workspace, and it is EmuWiz's own: the
/// user's Caprice32 configuration is never touched.
pub fn ensure_isolated_seed(
    directory: &Path,
    machine: Caprice32Machine,
    executable: &Path,
) -> Result<PathBuf, String> {
    let rom_directory = super::caprice32::firmware_directory(executable).ok_or_else(|| {
        "The Caprice32 ROM folder's path cannot be written into its configuration.".to_string()
    })?;
    // Checked before anything is created: nothing is ever made through a
    // link. The nearest existing ancestor must already be a real path.
    let through_link =
        || "The Caprice32 seed folder passes through a symbolic link; EmuWiz will not use it.";
    let existing = directory
        .ancestors()
        .find(|ancestor| std::fs::symlink_metadata(ancestor).is_ok())
        .ok_or_else(through_link)?;
    if !is_canonical(existing) {
        return Err(through_link().into());
    }
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("The Caprice32 seed folder could not be created: {error}"))?;
    if !is_canonical(directory) {
        return Err(through_link().into());
    }
    let path = directory.join(seed_file_name(machine));
    let expected = isolated_config_seed(machine, &rom_directory);
    let current = match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && metadata.len() == expected.len() as u64 => {
            read_bound_file(&path, expected.len() as u64)
                .ok()
                .map(|(bytes, _)| bytes)
        }
        _ => None,
    };
    if current.as_deref() != Some(expected.as_bytes()) {
        write_owned_file(&path, expected.as_bytes())
            .map_err(|error| format!("The Caprice32 config seed was not written: {error}"))?;
    }
    Ok(path)
}

/// One specific thing between the user and a launch, in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caprice32SetupBlocker {
    EmulatorMissing,
    EmulatorUnsafe(PathBuf),
    EmulatorAmbiguous(Vec<PathBuf>),
    /// Caprice32 is only reachable through a `PATH` symbolic link. Its real
    /// program can be selected explicitly.
    EmulatorOnlyThroughLink {
        link: PathBuf,
        target: Option<PathBuf>,
    },
    MachineNotChosen,
    FirmwareMissing {
        folder: PathBuf,
        missing: Vec<&'static str>,
    },
    FirmwareUnreadable(String),
    UnverifiedFirmwareNotAccepted,
    /// The ROMs this model loads are not the bytes the user accepted.
    FirmwareChangedSinceAccepted,
    DisposableSessionNotAcknowledged,
}

impl std::fmt::Display for Caprice32SetupBlocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmulatorMissing => f.write_str(
                "Caprice32 is not installed, or the selected program is gone. Install Caprice32 or select its program.",
            ),
            Self::EmulatorUnsafe(path) => write!(
                f,
                "{} is not a regular, executable, non-symlinked program. Select the real Caprice32 program.",
                path.display()
            ),
            Self::EmulatorAmbiguous(paths) => write!(
                f,
                "More than one Caprice32 program was found ({}). Select which one to use.",
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::EmulatorOnlyThroughLink {
                link,
                target: Some(target),
            } => write!(
                f,
                "{} is a symbolic link, which EmuWiz does not follow by itself. Select its real program {} to use it.",
                link.display(),
                target.display()
            ),
            Self::EmulatorOnlyThroughLink { link, target: None } => write!(
                f,
                "{} is a symbolic link to something that is not a usable program. Select the real Caprice32 program.",
                link.display()
            ),
            Self::MachineNotChosen => f.write_str("Choose the CPC model: CPC 464, CPC 664 or CPC 6128."),
            Self::FirmwareMissing { folder, missing } => write!(
                f,
                "Caprice32 needs {} in {}. EmuWiz does not supply or download firmware.",
                missing.join(" and "),
                folder.display()
            ),
            Self::FirmwareUnreadable(detail) => write!(
                f,
                "The Caprice32 system ROMs cannot be read: {detail}."
            ),
            Self::UnverifiedFirmwareNotAccepted => f.write_str(
                "The system ROMs are present but EmuWiz cannot verify their contents. Confirm that you accept using them.",
            ),
            Self::FirmwareChangedSinceAccepted => f.write_str(
                "The system ROMs for this model are not the files you accepted (they changed, or the model or program changed). Confirm again to accept the current files.",
            ),
            Self::DisposableSessionNotAcknowledged => write!(
                f,
                "Confirm the temporary session: {DISPOSABLE_SESSION_WARNING}"
            ),
        }
    }
}

/// One system ROM the chosen model loads, as it is right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caprice32RomPresence {
    pub name: &'static str,
    pub path: PathBuf,
    pub present: bool,
}

/// The setup as it stands right now. Read-only: nothing is written or run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caprice32Resolution {
    /// The one program a launch would use, when there is exactly one.
    pub executable: Option<PathBuf>,
    /// That program's file identity when this check ran. Play binds it, so
    /// a program replaced after Play was offered is refused at click time.
    pub executable_identity: Option<CapturedFileIdentity>,
    /// Every eligible program found on `PATH`, for the setup panel.
    pub discovered: Vec<PathBuf>,
    pub symlink_refusals: Vec<SymlinkedExecutable>,
    pub firmware: FirmwareReadiness,
    /// `<program folder>/rom`, once a program is known.
    pub rom_folder: Option<PathBuf>,
    /// The ROMs the chosen model loads, once a program and model are known.
    pub roms: Vec<Caprice32RomPresence>,
    /// The ROM bytes as captured now; what "accept" records.
    pub current_roms: Vec<AcceptedRom>,
    /// The models that can run disk games with the ROM files already in the
    /// rom folder (every file the model loads is there, the disc ROM
    /// included), best first. What a CPC 464 choice is offered instead; empty
    /// when no program is known or no such model has its files.
    pub disc_ready_machines: Vec<Caprice32Machine>,
    pub blockers: Vec<Caprice32SetupBlocker>,
    /// The user has stored at least one choice.
    pub configured: bool,
}

/// Profile id of a setup that has no usable program yet. It never matches a
/// launchable profile, so it can only ever name a blocked candidate.
pub const UNSELECTED_PROFILE_ID: &str = "caprice32:unselected";

impl Caprice32Resolution {
    pub fn eligible(&self) -> bool {
        self.blockers.is_empty()
    }

    /// A short, bounded id for the selected program: a digest of its path,
    /// so a long or non-UTF-8 path cannot exceed Core's profile-id limit.
    pub fn profile_id(&self) -> Option<String> {
        self.executable.as_ref().map(|path| {
            let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
            format!("{ADAPTER_ID}:{}", hex(&digest[..8]))
        })
    }

    /// The planner candidate. Present whenever there is something for the
    /// user to act on: a Caprice32 program (or a `PATH` link to one) was
    /// found, or a setup was started. Without a usable program it is a
    /// blocked candidate, so the setup panel stays reachable.
    pub fn standalone_input(&self) -> Option<StandaloneProfileInput> {
        if self.executable.is_none()
            && self.discovered.is_empty()
            && self.symlink_refusals.is_empty()
            && !self.configured
        {
            return None;
        }
        Some(StandaloneProfileInput {
            adapter_id: ADAPTER_ID,
            profile_id: self
                .profile_id()
                .unwrap_or_else(|| UNSELECTED_PROFILE_ID.into()),
            profile_path: self.executable.clone(),
            eligible: self.eligible(),
            firmware: self.firmware,
        })
    }

    /// One sentence for the first thing to fix.
    pub fn first_blocker(&self) -> Option<String> {
        self.blockers.first().map(ToString::to_string)
    }
}

fn capture_roms(binding: &FirmwareBinding) -> Vec<AcceptedRom> {
    binding
        .roms()
        .map(|(path, digest, size)| AcceptedRom {
            path: path.to_owned(),
            sha256: hex(digest),
            size,
        })
        .collect()
}

pub fn resolve_setup(setup: &Caprice32Setup, path_env: Option<&OsStr>) -> Caprice32Resolution {
    let mut blockers = Vec::new();
    let discovery = discover_executables(&[], path_env);
    // One program reached through two PATH entries is one program.
    let mut discovered: Vec<PathBuf> = discovery
        .executables
        .iter()
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .filter(|path| executable_identity(path).is_ok())
        .collect();
    discovered.sort();
    discovered.dedup();
    // Presence and type only: the program's bytes are bound when a launch is
    // planned, not on every redraw of a readiness page.
    let mut bound_identity = None;
    let executable = match &setup.executable {
        Some(path) => match executable_identity(path) {
            Ok(identity) if is_canonical(path) => {
                bound_identity = Some(identity);
                Some(path.clone())
            }
            Ok(_) | Err(ExecutableRefusal::Unsafe) => {
                blockers.push(Caprice32SetupBlocker::EmulatorUnsafe(path.clone()));
                None
            }
            Err(ExecutableRefusal::Missing) => {
                blockers.push(Caprice32SetupBlocker::EmulatorMissing);
                None
            }
        },
        None => match discovered.as_slice() {
            [only] => {
                bound_identity = executable_identity(only).ok();
                Some(only.clone())
            }
            [] => {
                blockers.push(match discovery.symlink_refusals.first() {
                    Some(refused) => Caprice32SetupBlocker::EmulatorOnlyThroughLink {
                        link: refused.link.clone(),
                        target: refused.eligible_target.clone(),
                    },
                    None => Caprice32SetupBlocker::EmulatorMissing,
                });
                None
            }
            several => {
                blockers.push(Caprice32SetupBlocker::EmulatorAmbiguous(several.to_vec()));
                None
            }
        },
    };
    if setup.machine.is_none() {
        blockers.push(Caprice32SetupBlocker::MachineNotChosen);
    }
    let rom_folder = executable
        .as_deref()
        .and_then(Path::parent)
        .map(|parent| parent.join("rom"));
    let mut firmware = FirmwareReadiness::Unknown;
    let mut roms = Vec::new();
    let mut current_roms = Vec::new();
    if let (Some(executable), Some(machine), Some(folder)) =
        (executable.as_deref(), setup.machine, rom_folder.as_deref())
    {
        roms = machine
            .required_roms()
            .iter()
            .map(|&name| {
                let path = folder.join(name);
                let present = std::fs::symlink_metadata(&path)
                    .is_ok_and(|meta| meta.is_file() && meta.len() > 0);
                Caprice32RomPresence {
                    name,
                    path,
                    present,
                }
            })
            .collect();
        match FirmwareBinding::capture(executable, machine) {
            Ok(binding) => {
                firmware = binding.readiness();
                current_roms = capture_roms(&binding);
            }
            Err(Caprice32Error::FirmwareMissing) => {
                firmware = FirmwareReadiness::Missing;
                let mut missing: Vec<&'static str> = roms
                    .iter()
                    .filter(|rom| !rom.present)
                    .map(|rom| rom.name)
                    .collect();
                // Present but refused (a link, oversized): name them all.
                if missing.is_empty() {
                    missing = machine.required_roms().to_vec();
                }
                blockers.push(Caprice32SetupBlocker::FirmwareMissing {
                    folder: folder.to_owned(),
                    missing,
                });
            }
            Err(error) => {
                firmware = FirmwareReadiness::Missing;
                blockers.push(Caprice32SetupBlocker::FirmwareUnreadable(error.to_string()));
            }
        }
    }
    if firmware == FirmwareReadiness::PresentUnverified {
        if setup.accepted_roms.is_empty() {
            blockers.push(Caprice32SetupBlocker::UnverifiedFirmwareNotAccepted);
        } else if setup.accepted_roms != current_roms {
            blockers.push(Caprice32SetupBlocker::FirmwareChangedSinceAccepted);
        }
    }
    if !setup.disposable_session_acknowledged {
        blockers.push(Caprice32SetupBlocker::DisposableSessionNotAcknowledged);
    }
    let rom_file_present = |folder: &Path, name: &str| {
        std::fs::symlink_metadata(folder.join(name))
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    };
    let disc_ready_machines = rom_folder
        .as_deref()
        .map(|folder| {
            [Caprice32Machine::Cpc6128, Caprice32Machine::Cpc664]
                .into_iter()
                .filter(|machine| {
                    machine.has_disc_rom()
                        && machine
                            .required_roms()
                            .iter()
                            .all(|name| rom_file_present(folder, name))
                })
                .collect()
        })
        .unwrap_or_default();
    Caprice32Resolution {
        disc_ready_machines,
        executable,
        executable_identity: bound_identity,
        discovered,
        symlink_refusals: discovery.symlink_refusals,
        firmware,
        rom_folder,
        roms,
        current_roms,
        blockers,
        configured: *setup != Caprice32Setup::default(),
    }
}

/// Why a launch did not happen. `Display` is the sentence the user reads.
#[derive(Debug)]
pub enum Caprice32LaunchRefusal {
    Setup(String),
    /// The game file is not the one that was offered, is not a supported
    /// container, or has no catalogue-verified Amstrad CPC identity.
    Game(String),
    Core(Caprice32Error),
    /// The scratch workspace could not be opened at all.
    Workspace(String),
}

impl std::fmt::Display for Caprice32LaunchRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Setup(detail) | Self::Game(detail) => {
                write!(f, "Caprice32 was not started: {detail}")
            }
            Self::Core(error) => write!(f, "Caprice32 was not started: {error}."),
            Self::Workspace(detail) => write!(
                f,
                "Caprice32 was not started: the temporary launch workspace is unavailable ({detail})."
            ),
        }
    }
}
impl std::error::Error for Caprice32LaunchRefusal {}

/// A catalogue-verified Amstrad CPC identity for one exact file.
///
/// Only a whole-file catalogue (DAT) match for these very bytes may produce
/// one: never a file suffix, a container header, a folder name, a scanner
/// hint or RetroArch's launch-only `unverified:` key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedCpcIdentity {
    game_key: String,
    matched_algorithm: String,
    matched_value: String,
}

impl VerifiedCpcIdentity {
    /// `game_key` is the canonical key of the matched catalogue entry;
    /// `matched_algorithm`/`matched_value` the whole-file digest the
    /// catalogue entry lists (e.g. `sha1`, hex). [`verify_selected_cpc`]
    /// hashes the bytes it read with that algorithm and requires this value,
    /// so an answer from saved evidence alone never vouches for other bytes.
    pub fn from_catalogue_match(
        game_key: String,
        matched_algorithm: String,
        matched_value: String,
    ) -> Result<Self, String> {
        if game_key.trim().is_empty()
            || game_key.starts_with(UNVERIFIED_KEY_PREFIX)
            || matched_algorithm.trim().is_empty()
            || matched_value.trim().is_empty()
        {
            return Err("this is not a catalogue-verified Amstrad CPC identity".into());
        }
        Ok(Self {
            game_key,
            matched_algorithm,
            matched_value,
        })
    }

    /// From the TOSEC click-time recheck; only an Amstrad CPC match.
    pub fn from_tosec_match(matched: TosecDiskLaunchIdentity) -> Result<Self, String> {
        if matched.platform != TosecDiskPlatform::AmstradCpc {
            return Err("the catalogue entry is not an Amstrad CPC game".into());
        }
        Self::from_catalogue_match(
            matched.game_key,
            matched.matched_algorithm,
            matched.matched_value,
        )
    }

    pub fn game_key(&self) -> &str {
        &self.game_key
    }
}

/// The click-time catalogue identity of `path` from the catalogue database
/// and DAT configuration given (this process's own in production). The
/// digest it carries is compared with the launched bytes by
/// [`verify_selected_cpc`].
pub fn catalogue_identity_at(
    database_path: &Path,
    dat_sources_config: &Path,
    path: &Path,
    expected_game_key: &str,
) -> Result<VerifiedCpcIdentity, String> {
    VerifiedCpcIdentity::from_tosec_match(super::tosec_disk_launch::recheck_tosec_disk_identity(
        database_path,
        dat_sources_config,
        path,
        TosecDiskPlatform::AmstradCpc,
        expected_game_key,
    )?)
}

/// Whether `game_key` could name a catalogue-verified identity at all. A
/// cheap offer-time filter; the click-time identity check is the gate.
pub fn is_identity_key(game_key: &str) -> bool {
    !game_key.trim().is_empty() && !game_key.starts_with(UNVERIFIED_KEY_PREFIX)
}

/// The container a supported file claims by its suffix, or `None`.
pub fn media_format_for(path: &Path) -> Option<Caprice32MediaFormat> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "dsk" => Some(Caprice32MediaFormat::Dsk),
        "cdt" => Some(Caprice32MediaFormat::Cdt),
        _ => None,
    }
}

/// Re-reads the selected game through one descriptor and proves it is still
/// the offered file, that `identify` finds a catalogue-verified Amstrad CPC
/// identity for exactly these bytes, that the identity is the one Play was
/// offered for, and that the container header matches the suffix.
///
/// `identify` receives the path, the freshly computed whole-file SHA-256 and
/// the size, and answers from the catalogue. Its answer is never trusted for
/// the bytes: the digest the catalogue entry lists is recomputed here from
/// exactly the bytes read, which are the bytes the private copy is bound to.
pub fn verify_selected_cpc(
    path: &Path,
    expected_game_key: &str,
    offered: &CapturedFileIdentity,
    identify: impl FnOnce(&Path, &[u8; 32], u64) -> Result<VerifiedCpcIdentity, String>,
) -> Result<Caprice32Media, Caprice32LaunchRefusal> {
    let game = Caprice32LaunchRefusal::Game;
    let Some(format) = media_format_for(path) else {
        return Err(game(
            "only a direct .dsk disk or .cdt tape image is supported; other Amstrad CPC formats are not launched.".into(),
        ));
    };
    if !is_identity_key(expected_game_key) {
        return Err(game(
            "this game has no catalogue-verified Amstrad CPC identity. RetroArch's Caprice32 core can still play it."
                .into(),
        ));
    }
    // A game reached through a library link is read at its real file; the
    // row stays the game's path (the launch resolves it again).
    let real = super::linked_content::file_to_check(path)
        .map_err(|detail| game(format!("{detail}. Recheck this game.")))?;
    let (bytes, identity) = read_bound_file(&real, MAX_MEDIA_BYTES)
        .map_err(|detail| game(format!("{detail}. Recheck this game.")))?;
    if identity != *offered {
        return Err(game(
            "the game file changed since Play was offered. Recheck this game.".into(),
        ));
    }
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    let verified = identify(path, &digest, bytes.len() as u64).map_err(|detail| {
        game(format!(
            "no catalogue-verified Amstrad CPC identity for this exact file ({detail})."
        ))
    })?;
    // The catalogue may have read the file itself: it must still be the
    // very file (and so the very bytes) hashed above.
    let after = std::fs::symlink_metadata(path)
        .map(|metadata| CapturedFileIdentity::capture(&metadata))
        .map_err(|error| game(format!("{} cannot be read: {error}", path.display())))?;
    if after != identity {
        return Err(game(
            "the game file changed while it was being checked. Recheck this game.".into(),
        ));
    }
    // The catalogue's own whole-file digest, against the bytes read above
    // (whose SHA-256 binds the private copy). Saved evidence is checked by
    // size and modification second only, so a same-size swap within that
    // second must be caught here.
    if !super::hatari_session::dat_digest_matches(
        &bytes,
        &verified.matched_algorithm,
        &verified.matched_value,
    ) {
        return Err(game(
            "this file's bytes are not the ones its catalogue-verified entry lists (it was changed or replaced). Recheck this game."
                .into(),
        ));
    }
    if verified.game_key != expected_game_key {
        return Err(game(
            "the file's catalogue identity is not the game Play was offered for. Recheck this game."
                .into(),
        ));
    }
    let header_ok = match format {
        Caprice32MediaFormat::Dsk => super::caprice32::dsk_container(&bytes).is_some(),
        Caprice32MediaFormat::Cdt => bytes.starts_with(b"ZXTape!\x1a"),
        _ => false,
    };
    if !header_ok {
        return Err(game(
            "this file does not have the container header its name claims, so EmuWiz will not hand it to Caprice32."
                .into(),
        ));
    }
    Ok(Caprice32Media {
        path: path.to_owned(),
        format,
        identity: CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: PLATFORM_ID.into(),
            game_key: verified.game_key,
        }),
        platform_evidence: LocalEvidenceStrength::Verified,
        verified_source_sha256: digest,
    })
}

/// The typed profile for a fully resolved setup. Fails with the first setup
/// blocker; never fills in a missing choice.
pub fn profile_from_setup(
    setup: &Caprice32Setup,
    resolution: &Caprice32Resolution,
    seed_directory: &Path,
) -> Result<Caprice32Profile, Caprice32LaunchRefusal> {
    if let Some(blocker) = resolution.first_blocker() {
        return Err(Caprice32LaunchRefusal::Setup(blocker));
    }
    let incomplete = || Caprice32LaunchRefusal::Setup("the Caprice32 setup is incomplete.".into());
    let executable = resolution.executable.clone().ok_or_else(incomplete)?;
    let machine = setup.machine.ok_or_else(incomplete)?;
    if setup.accepted_roms.is_empty() || setup.accepted_roms != resolution.current_roms {
        return Err(incomplete());
    }
    let isolated_seed = ensure_isolated_seed(seed_directory, machine, &executable)
        .map_err(Caprice32LaunchRefusal::Setup)?;
    Ok(Caprice32Profile {
        id: resolution.profile_id().ok_or_else(incomplete)?,
        executable,
        machine,
        isolated_seed,
        accept_present_unverified_roms: true,
        disposable_session_acknowledged: setup.disposable_session_acknowledged,
    })
}

/// A started disposable session. Dropping it does not stop the emulator; the
/// workspace stays owned by the watcher until the emulator exits.
pub struct LaunchedCaprice32 {
    pub process: SandboxedProcess,
    pub workspace: PathBuf,
    pub machine: Caprice32Machine,
    pub format: Caprice32MediaFormat,
    /// What Caprice32 was told to type after reset; `None` leaves it at the
    /// BASIC prompt for the user.
    pub autostart: Option<Caprice32Autostart>,
    /// Older workspaces the startup sweep could not remove, with the reason.
    pub startup_cleanup_skipped: Vec<(PathBuf, String)>,
}

/// The whole click-time path: reload the setup, re-resolve the program and
/// firmware, re-verify the game file and its catalogue identity, plan, copy
/// into a private workspace and spawn. Every step is fresh; nothing is
/// trusted from the earlier preview.
#[allow(clippy::too_many_arguments)]
pub fn launch_selected_cpc(
    paths: &Caprice32Paths,
    path_env: Option<&OsStr>,
    expected_profile_id: &str,
    expected_executable: &CapturedFileIdentity,
    game: &Path,
    expected_game_key: &str,
    offered: &CapturedFileIdentity,
    identify: impl FnOnce(&Path, &[u8; 32], u64) -> Result<VerifiedCpcIdentity, String>,
    open_manager: impl FnOnce() -> Result<(SandboxManager, CleanupReport), SafeLaunchSandboxError>,
) -> Result<LaunchedCaprice32, Caprice32LaunchRefusal> {
    let setup = load_setup(&paths.setup_file).map_err(Caprice32LaunchRefusal::Setup)?;
    let resolution = resolve_setup(&setup, path_env);
    if let Some(blocker) = resolution.first_blocker() {
        return Err(Caprice32LaunchRefusal::Setup(blocker));
    }
    if resolution.profile_id().as_deref() != Some(expected_profile_id)
        || resolution.executable_identity.as_ref() != Some(expected_executable)
    {
        return Err(Caprice32LaunchRefusal::Setup(
            "the Caprice32 program changed since Play was offered. Recheck this game.".into(),
        ));
    }
    let media = verify_selected_cpc(game, expected_game_key, offered, identify)?;
    let profile = profile_from_setup(&setup, &resolution, &paths.seed_directory)?;
    let plan = plan_caprice32(&profile, &media).map_err(Caprice32LaunchRefusal::Core)?;
    // The plan hashed the ROMs Caprice32 will load. They must be the very
    // bytes the user accepted, not merely files with the same names.
    if capture_roms(plan.firmware()) != setup.accepted_roms {
        return Err(Caprice32LaunchRefusal::Setup(
            "a system ROM is no longer the file you accepted. Confirm the ROMs again in the Caprice32 setup."
                .into(),
        ));
    }
    let (manager, cleanup) =
        open_manager().map_err(|error| Caprice32LaunchRefusal::Workspace(error.to_string()))?;
    let prepared = plan
        .prepare(&manager, &profile, &media)
        .map_err(Caprice32LaunchRefusal::Core)?;
    let workspace = prepared.workspace_path().to_owned();
    let autostart = plan.autostart().cloned();
    let process = prepared
        .spawn(&profile, &media)
        .map_err(Caprice32LaunchRefusal::Core)?;
    Ok(LaunchedCaprice32 {
        process,
        workspace,
        machine: profile.machine,
        format: media.format,
        autostart,
        startup_cleanup_skipped: cleanup.skipped,
    })
}
