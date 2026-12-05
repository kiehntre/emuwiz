//! Verified lossless recompression through an external tool: GameCube and
//! Wii ISO to RVZ.
//!
//! The same transaction rules as the CUE/BIN to CHD and WUD/WUX converters:
//!
//! * The tool writes into a private stage beside the destination. Nothing
//!   appears at the destination until every check has passed.
//! * A successful exit is not success. The staged output is decompressed again
//!   into the stage and the restored file must have the source's exact size
//!   and SHA-256 (streamed) before anything is published.
//! * Publication is a journaled, no-clobber move through the shared Repair
//!   transaction engine, so History and Undo work as for any other move.
//! * The original stays where it is by default. Only an explicit
//!   [`RecompressSourceMode::QuarantineSource`] moves it, after a confirmed
//!   publication, into a recoverable quarantine folder with a second, linked
//!   journal. It is never deleted here. [`rollback_recompress`] puts the
//!   original back and proves its content before it withdraws the output.
//! * Symlinks, symlinked parents, network and FUSE (remote-backed) locations
//!   are refused before anything is read in full or written.
//! * The tool runs with an empty environment, a private HOME inside the
//!   stage, no network, a read-only view of everything except the stage, and
//!   a deadline. Its path, version and SHA-256 are recorded in the receipt.
//!
//! Emulator compatibility is not tested here and never claimed.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::dat::rename_apply::identity::capture_identity;
use crate::dat::rename_apply::journal::{journal_path, read_journal, write_journal};
use crate::dat::rename_apply::model::{
    ObjectIdentity, ObjectKind, RenameTransaction, RollbackResult, TransactionState,
    TransactionSummary,
};
use crate::dat::sources::now_unix;
use crate::psp_reversible_shrink::bounded;
use crate::repair::execute::{
    RepairApplyExecution, RepairExecutionError, RepairExecutionOptions, RepairReverifyOutcome,
    RepairTransactionResult, apply_repair_transaction, build_repair_transaction,
    reverify_transaction, rollback_repair_transaction,
};
use crate::repair::plan::{RepairPlanId, build_repair_plan};
use crate::repair::proposal::{
    RepairAction, RepairEvidence, RepairEvidenceKind, RepairProposal, RepairProposalId, SafetyState,
};
use crate::wiiu_conversion::{digest_hex, safe_destination, safe_parent};

/// Staging directory prefix, beside the destination.
pub const RECOMPRESS_STAGING_PREFIX: &str = ".emuwiz-recompress-";
/// Quarantine sub-directory used by [`RecompressSourceMode::QuarantineSource`].
pub const RECOMPRESS_QUARANTINE_SUBDIR: &str = "lossless-recompress";
/// The only sandbox launcher the executor uses. Never looked up on PATH.
pub const REVIEWED_BWRAP_PATH: &str = crate::launch::dosbox_sandbox::BWRAP_PATH;
/// Journal key carrying the receipt and the original's recovery proof.
const RECEIPT_KEY: &str = "lossless_recompress";
const OUTPUT_ID_KEY: &str = "lossless_recompress_output_id";
const STAGED_OUTPUT: &str = "output.rvz";
const RESTORED: &str = "restored.iso";
const TOOL_HOME: &str = "tool-home";
/// Room kept free beyond the two full-size files the stage can hold.
const FREE_SPACE_MARGIN: u64 = 64 * 1024 * 1024;
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const FUSE_SUPER_MAGIC: u32 = 0x6573_5546;
const GAMECUBE_MAGIC: [u8; 4] = [0xc2, 0x33, 0x9f, 0x3d];
const WII_MAGIC: [u8; 4] = [0x5d, 0x1c, 0x9e, 0xa3];

/// The routes proven with a real tool and a byte-exact round trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecompressRoute {
    GameCubeIsoToRvz,
    WiiIsoToRvz,
}

impl RecompressRoute {
    /// rom-converto's command family for this console.
    fn family(self) -> &'static str {
        match self {
            Self::GameCubeIsoToRvz => "dol",
            Self::WiiIsoToRvz => "rvl",
        }
    }

    pub fn policy(self) -> &'static str {
        match self {
            Self::GameCubeIsoToRvz => "rom-converto-gamecube-iso-to-rvz-v1",
            Self::WiiIsoToRvz => "rom-converto-wii-iso-to-rvz-v1",
        }
    }

    fn source_extensions(self) -> &'static [&'static str] {
        match self {
            Self::GameCubeIsoToRvz => &["iso", "gcm"],
            Self::WiiIsoToRvz => &["iso"],
        }
    }

    /// The route for a planner request, if this executor has one.
    pub fn for_planner(
        platform: crate::conversion_planner::ConversionPlatform,
        source: crate::conversion_planner::ConversionFormat,
        target: crate::conversion_planner::ConversionFormat,
    ) -> Option<Self> {
        use crate::conversion_planner::{ConversionFormat as F, ConversionPlatform as P};
        match (platform, source, target) {
            (P::GameCube, F::Iso, F::Rvz) => Some(Self::GameCubeIsoToRvz),
            (P::Wii, F::Iso, F::Rvz) => Some(Self::WiiIsoToRvz),
            _ => None,
        }
    }

    /// Reads the disc header's magic words (32 bytes) and names the route.
    /// A Wii disc carries its magic at 0x18, a GameCube disc at 0x1c.
    pub fn detect(header: &[u8]) -> Option<Self> {
        if header.len() < 0x20 {
            return None;
        }
        if header[0x18..0x1c] == WII_MAGIC {
            Some(Self::WiiIsoToRvz)
        } else if header[0x1c..0x20] == GAMECUBE_MAGIC {
            Some(Self::GameCubeIsoToRvz)
        } else {
            None
        }
    }
}

/// What happens to the original after a verified, published conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RecompressSourceMode {
    /// The original stays where it is. No space is reclaimed.
    #[default]
    KeepSource,
    /// The original is moved (never deleted) into the quarantine folder.
    QuarantineSource,
}

#[derive(Debug)]
pub enum RecompressError {
    /// Refused before anything was written.
    Refused(String),
    ToolUnavailable(String),
    InsufficientSpace {
        needed: u64,
        available: u64,
    },
    Cancelled,
    /// The original changed after it was reviewed. Nothing was published.
    StaleSource(PathBuf),
    /// The tool failed or timed out. Nothing was published.
    ToolFailed(String),
    /// The round trip did not restore the original. Nothing was published.
    VerificationFailed(String),
    /// The journal may have reached publication; keep this directory.
    Transaction {
        detail: String,
        recovery_directory: PathBuf,
    },
}

impl std::fmt::Display for RecompressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => write!(f, "conversion refused: {reason}"),
            Self::ToolUnavailable(reason) => write!(f, "conversion tool unavailable: {reason}"),
            Self::InsufficientSpace { needed, available } => write!(
                f,
                "not enough free space: {available} bytes available, {needed} needed"
            ),
            Self::Cancelled => write!(f, "conversion cancelled; nothing was published"),
            Self::StaleSource(path) => {
                write!(
                    f,
                    "the original changed during conversion: {}",
                    path.display()
                )
            }
            Self::ToolFailed(reason) => write!(f, "conversion tool failed: {reason}"),
            Self::VerificationFailed(reason) => {
                write!(f, "round-trip verification failed: {reason}")
            }
            Self::Transaction {
                detail,
                recovery_directory,
            } => write!(
                f,
                "conversion transaction failed: {detail} (recovery directory {})",
                recovery_directory.display()
            ),
        }
    }
}

impl std::error::Error for RecompressError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Isolation {
    /// bubblewrap: no network, everything read-only except the stage.
    Bubblewrap(PathBuf),
    /// Unit tests only: empty environment and private HOME, no namespaces.
    #[cfg(test)]
    Direct,
}

/// A probed rom-converto command-line binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecompressTool {
    pub path: PathBuf,
    /// As the tool reports it, e.g. `rom-converto 0.15.0`.
    pub version: String,
    pub sha256: String,
    isolation: Isolation,
}

/// Where a rom-converto CLI is looked for when the caller names none. Fixed
/// locations only; PATH is never searched.
pub fn rom_converto_candidates(home: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = home.filter(|home| home.is_absolute()) {
        candidates.push(home.join("bin/rom-converto-cli"));
        candidates.push(home.join(".local/bin/rom-converto-cli"));
    }
    candidates.push(PathBuf::from("/usr/local/bin/rom-converto-cli"));
    candidates.push(PathBuf::from("/usr/bin/rom-converto-cli"));
    candidates
}

fn regular_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if !path.is_absolute() {
        return Err(format!("{} is not an absolute path", path.display()));
    }
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if metadata.permissions().mode() & 0o111 == 0 {
        return Err(format!("{} is not executable", path.display()));
    }
    Ok(())
}

impl RecompressTool {
    /// Probes `path` (a regular, executable, non-symlink file) inside the
    /// sandbox and records its version and SHA-256. Fails closed when the
    /// sandbox launcher is missing: the tool is never run without it.
    pub fn probe(path: &Path) -> Result<Self, RecompressError> {
        let bwrap = PathBuf::from(REVIEWED_BWRAP_PATH);
        regular_executable(&bwrap).map_err(|reason| {
            RecompressError::ToolUnavailable(format!(
                "the sandbox launcher is needed to run the converter without network access: {reason}"
            ))
        })?;
        Self::probe_with(path, Isolation::Bubblewrap(bwrap))
    }

    /// The first usable candidate from [`rom_converto_candidates`].
    pub fn find(home: Option<&Path>) -> Result<Self, RecompressError> {
        let mut last = RecompressError::ToolUnavailable("rom-converto-cli is not installed".into());
        for candidate in rom_converto_candidates(home) {
            if fs::symlink_metadata(&candidate).is_err() {
                continue;
            }
            match Self::probe(&candidate) {
                Ok(tool) => return Ok(tool),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    fn probe_with(path: &Path, isolation: Isolation) -> Result<Self, RecompressError> {
        regular_executable(path).map_err(RecompressError::ToolUnavailable)?;
        let sha256 = capture_identity(path)
            .ok()
            .and_then(|identity| identity.freshness)
            .map(|freshness| digest_hex(freshness.sha256))
            .ok_or_else(|| {
                RecompressError::ToolUnavailable(format!("{} could not be read", path.display()))
            })?;
        let scratch = tempfile::Builder::new()
            .prefix("emuwiz-recompress-probe-")
            .tempdir()
            .map_err(|error| RecompressError::ToolUnavailable(error.to_string()))?;
        let mut tool = Self {
            path: path.to_path_buf(),
            version: String::new(),
            sha256,
            isolation,
        };
        let home = scratch.path().join(TOOL_HOME);
        fs::create_dir(&home)
            .map_err(|error| RecompressError::ToolUnavailable(error.to_string()))?;
        let finished = run(
            tool.command(
                scratch.path(),
                &["--no-update-check".into(), "--version".into()],
            ),
            VERSION_TIMEOUT,
        )
        .map_err(RecompressError::ToolUnavailable)?;
        let text = String::from_utf8_lossy(&finished);
        let version = text
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("rom-converto "))
            .filter(|line| line.len() <= 64)
            .ok_or_else(|| {
                RecompressError::ToolUnavailable(format!(
                    "{} did not report a rom-converto version",
                    path.display()
                ))
            })?;
        tool.version = version.to_string();
        Ok(tool)
    }

    fn isolation_label(&self) -> &'static str {
        match self.isolation {
            Isolation::Bubblewrap(_) => {
                "bubblewrap: no network, read-only filesystem except the stage, empty environment"
            }
            #[cfg(test)]
            Isolation::Direct => "test-only: empty environment, no sandbox",
        }
    }

    /// The process to start for `args`, with `stage` as the only writable
    /// place. The environment is emptied in every mode.
    fn command(&self, stage: &Path, args: &[std::ffi::OsString]) -> Command {
        let home = stage.join(TOOL_HOME);
        let mut command = match &self.isolation {
            Isolation::Bubblewrap(bwrap) => {
                let mut command = Command::new(bwrap);
                command.args(sandbox_args(stage, &home)).arg(&self.path);
                command
            }
            #[cfg(test)]
            Isolation::Direct => Command::new(&self.path),
        };
        command
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .current_dir(stage);
        command
    }
}

/// bubblewrap arguments: the whole filesystem read-only, the stage writable,
/// no network, own PID namespace (so a timeout stops every descendant).
fn sandbox_args(stage: &Path, home: &Path) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    for word in [
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--bind",
    ] {
        args.push(word.into());
    }
    args.push(stage.into());
    args.push(stage.into());
    for word in [
        "--unshare-net",
        "--unshare-pid",
        "--unshare-ipc",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--setenv",
        "HOME",
    ] {
        args.push(word.into());
    }
    args.push(home.into());
    args.push("--chdir".into());
    args.push(stage.into());
    args
}

/// Runs to completion within `timeout`; returns stdout on a zero exit.
fn run(command: Command, timeout: Duration) -> Result<Vec<u8>, String> {
    match bounded::run_bounded(command, timeout) {
        Ok(finished) if finished.status.success() => Ok(finished.stdout_tail),
        Ok(finished) => Err(format!(
            "{}; stderr: {}",
            finished.status,
            bounded::tail_text(&finished.stderr_tail)
        )),
        Err(bounded::BoundedError::TimedOut {
            after,
            stop_error,
            reaped,
            pid,
            stderr_tail,
        }) => Err(format!(
            "process {pid} did not finish within {} s{}; stderr: {}",
            after.as_secs(),
            bounded::stop_summary(stop_error.as_deref(), reaped),
            bounded::tail_text(&stderr_tail)
        )),
        Err(bounded::BoundedError::Spawn(error)) => Err(format!("could not be started: {error}")),
        Err(bounded::BoundedError::Wait(error)) => Err(format!("waiting failed: {error}")),
    }
}

/// The longest the two tool runs of one conversion may take together before
/// EmuWiz stops them (each run has its own deadline).
pub fn worst_case_tool_time(source_size: u64) -> Duration {
    tool_timeout(source_size).saturating_mul(2)
}

/// 15 minutes plus one second per 256 KiB of image. Overflow-free.
fn tool_timeout(source_size: u64) -> Duration {
    Duration::from_secs(900u64.saturating_add(source_size / (256 * 1024)))
}

/// The stage can hold the output (never assumed smaller than the original)
/// and the restored copy at the same time.
pub fn required_free_bytes(source_size: u64) -> u64 {
    source_size
        .saturating_mul(2)
        .saturating_add(FREE_SPACE_MARGIN)
}

/// Why a location is not local storage, if it is not. An unreadable
/// filesystem type is treated as not local (fail closed).
fn remote_backed(path: &Path) -> Option<&'static str> {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return Some("its path cannot be checked");
    };
    // SAFETY: zeroed is a valid initial value for this plain C struct.
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path is NUL-terminated and the structure is writable.
    if unsafe { libc::statfs(path.as_ptr(), &mut stats) } != 0 {
        return Some("its filesystem type cannot be read");
    }
    let kind = stats.f_type as u32;
    if kind == FUSE_SUPER_MAGIC {
        Some("it is on a FUSE mount (archive or remote-backed)")
    } else if crate::identity_source::hashing::is_network_type(kind) {
        Some("it is on a network filesystem")
    } else {
        None
    }
}

/// Whether `path` lies inside a folder this module moves originals into. Such
/// a file is recovery material, never a conversion candidate.
fn in_recoverable_folder(path: &Path) -> bool {
    path.parent().is_some_and(|parent| {
        parent
            .components()
            .any(|component| component.as_os_str() == RECOMPRESS_QUARANTINE_SUBDIR)
    })
}

/// An executable plan: the reviewed original, bound by its full identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecompressPlan {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub route: RecompressRoute,
    pub source_identity: ObjectIdentity,
    pub source_sha256: String,
    pub source_size: u64,
    pub required_free_bytes: u64,
    pub tool: RecompressTool,
    pub source_mode: RecompressSourceMode,
}

/// Reviews `source` and `destination` and hashes the original once. Nothing
/// is written. `available_free_bytes` overrides the measured free space of
/// the destination's filesystem (callers normally pass `None`).
pub fn plan_recompress(
    source: &Path,
    destination: &Path,
    route: RecompressRoute,
    tool: &RecompressTool,
    source_mode: RecompressSourceMode,
    available_free_bytes: Option<u64>,
) -> Result<RecompressPlan, RecompressError> {
    let refuse = |reason: String| Err(RecompressError::Refused(reason));
    if !source.is_absolute() || !destination.is_absolute() {
        return refuse("source and destination must be absolute paths".into());
    }
    if source == destination {
        return refuse("source and destination are the same path".into());
    }
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| RecompressError::Refused(format!("{}: {error}", source.display())))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return refuse(format!(
            "{} is not a regular file (links are never followed)",
            source.display()
        ));
    }
    if !source.parent().is_some_and(safe_parent) {
        return refuse("the source folder path contains a link or is not a folder".into());
    }
    if in_recoverable_folder(source) {
        return refuse(
            "this file is an original that EmuWiz moved to its recoverable folder; use Undo to bring it back"
                .into(),
        );
    }
    let extension = |path: &Path| {
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
    };
    if !extension(source).is_some_and(|ext| route.source_extensions().contains(&ext.as_str())) {
        return refuse(format!(
            "{} is not a {} image",
            source.display(),
            route.source_extensions().join("/")
        ));
    }
    if extension(destination).as_deref() != Some("rvz") {
        return refuse("the destination must end in .rvz".into());
    }
    if fs::symlink_metadata(destination).is_ok() {
        return refuse(format!(
            "{} already exists; nothing is ever replaced",
            destination.display()
        ));
    }
    if !safe_destination(destination) {
        return refuse(
            "the destination folder must exist and contain no links, and the file name must be plain"
                .into(),
        );
    }
    let parent = destination.parent().unwrap_or(Path::new("/"));
    if let Some(reason) = remote_backed(source) {
        return refuse(format!("the original is not on local storage: {reason}"));
    }
    if let Some(reason) = remote_backed(parent) {
        return refuse(format!("the destination is not on local storage: {reason}"));
    }
    let mut header = [0u8; 0x20];
    let detected = fs::File::open(source)
        .and_then(|mut file| file.read_exact(&mut header))
        .ok()
        .and_then(|()| RecompressRoute::detect(&header));
    if detected != Some(route) {
        return refuse(format!(
            "{} does not carry the disc header this conversion needs",
            source.display()
        ));
    }
    let source_size = metadata.len();
    let needed = required_free_bytes(source_size);
    let available = available_free_bytes
        .or_else(|| crate::conversion_queue::available_space(destination))
        .ok_or_else(|| {
            RecompressError::Refused("free space on the destination cannot be measured".into())
        })?;
    if available < needed {
        return Err(RecompressError::InsufficientSpace { needed, available });
    }
    let source_identity = capture_identity(source)
        .map_err(|error| RecompressError::Refused(format!("{}: {error}", source.display())))?;
    let source_sha256 = regular_sha256(&source_identity)
        .ok_or_else(|| RecompressError::StaleSource(source.to_path_buf()))?;
    Ok(RecompressPlan {
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        route,
        source_size: source_identity.size_bytes,
        source_identity,
        source_sha256,
        required_free_bytes: needed,
        tool: tool.clone(),
        source_mode,
    })
}

fn regular_sha256(identity: &ObjectIdentity) -> Option<String> {
    (identity.kind == ObjectKind::RegularFile)
        .then_some(identity.freshness.as_ref())
        .flatten()
        .map(|freshness| digest_hex(freshness.sha256))
}

/// Same bytes, wherever the file now lives (a quarantine round trip may
/// cross filesystems, which changes the inode but not the content).
fn same_content(expected: &ObjectIdentity, current: &ObjectIdentity) -> bool {
    expected.size_bytes == current.size_bytes
        && regular_sha256(expected).is_some()
        && regular_sha256(expected) == regular_sha256(current)
}

/// What was done and proven. Stored in the output journal and returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecompressReceipt {
    pub version: u32,
    pub policy: String,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub source_bytes: u64,
    pub source_sha256: String,
    pub output_bytes: u64,
    pub output_sha256: String,
    /// SHA-256 of the file the tool restored from the staged output.
    pub restored_sha256: String,
    pub restored_bytes: u64,
    /// Original size minus output size. Reclaimed only once the original is
    /// released; with `KeepSource` no space has been freed.
    pub saved_bytes: i64,
    pub tool_path: PathBuf,
    pub tool_version: String,
    pub tool_sha256: String,
    pub compress_argv: Vec<String>,
    pub restore_argv: Vec<String>,
    pub isolation: String,
    pub source_mode: RecompressSourceMode,
    pub verification: String,
    pub emulator_compatibility: String,
    pub transaction_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RecoveryLink {
    receipt: RecompressReceipt,
    original_identity: ObjectIdentity,
    source_quarantine_id: Option<String>,
}

/// The outcome of the optional step that follows a published conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecompressSourceCleanup {
    NotRequested,
    /// Moved to this path and re-verified there.
    Quarantined(PathBuf),
    /// The output is published and verified, but the original could not be
    /// moved. It needs attention and is never reported as a full success.
    QuarantineFailed {
        detail: String,
        source_restored: bool,
    },
}

#[derive(Debug)]
pub struct RecompressTransaction {
    pub output: RepairTransactionResult,
    pub source_quarantine: Option<RepairTransactionResult>,
    pub source_cleanup: RecompressSourceCleanup,
    /// Set by Undo when the withdrawn output or its staging folder was left
    /// on disk instead of being removed, with the reason.
    pub undo_leftover: Option<String>,
    staged_path: PathBuf,
}

fn tool_args(
    route: RecompressRoute,
    operation: &str,
    input: &Path,
    output: &Path,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = [
        "--no-update-check",
        route.family(),
        "--no-cache",
        operation,
        "--on-conflict",
        "error",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    args.push(input.into());
    args.push(output.into());
    args
}

/// The exact tool arguments for a route, as recorded in the receipt and shown
/// by the planner. No compression level is named: the tool's default applies.
pub fn compress_argv(route: RecompressRoute, source: &Path, output: &Path) -> Vec<String> {
    lossy(&tool_args(route, "compress", source, output))
}

fn lossy(args: &[std::ffi::OsString]) -> Vec<String> {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), RecompressError> {
    if cancel.load(Ordering::Relaxed) {
        Err(RecompressError::Cancelled)
    } else {
        Ok(())
    }
}

fn revalidate(plan: &RecompressPlan) -> Result<(), RecompressError> {
    match capture_identity(&plan.source) {
        Ok(identity) if identity == plan.source_identity => Ok(()),
        _ => Err(RecompressError::StaleSource(plan.source.clone())),
    }
}

fn move_proposal(
    id: &str,
    from: &Path,
    to: &Path,
    identity: &ObjectIdentity,
    reason: &str,
    evidence: &str,
) -> Result<RepairProposal, String> {
    Ok(RepairProposal {
        id: RepairProposalId::new(id).ok_or("unsafe proposal id")?,
        action: RepairAction::MovePath {
            destination: to.to_path_buf(),
        },
        source_path: from.to_path_buf(),
        reason: reason.into(),
        evidence: vec![RepairEvidence::new(
            RepairEvidenceKind::UserRequestedOrganisation,
            evidence,
        )],
        expected_source_identity: Some(identity.clone()),
        originating_audit: None,
        safety: SafetyState::Safe,
        blockers: Vec::new(),
        warnings: Vec::new(),
        dat_source_id: None,
        dat_source_display: None,
        game_name: None,
        rom_name: None,
        verdict_label: Some("Verified lossless recompression".into()),
        match_confident: true,
        is_outer_archive: false,
        is_outer_archive_verified: false,
        survivor_path: None,
    })
}

fn transaction_for(
    plan_id: &str,
    policy: &str,
    proposal: RepairProposal,
) -> Result<RenameTransaction, String> {
    let plan = build_repair_plan(
        RepairPlanId::new(plan_id).ok_or("unsafe plan id")?,
        0,
        now_unix(),
        Some(policy.into()),
        vec![proposal],
    );
    build_repair_transaction(&plan).map_err(|error| error.to_string())
}

/// Accepts an apply only when the one journaled move settled and was
/// re-verified at its destination (the shared engine can return `Ok` with the
/// transaction in `ApplyFailed`).
fn confirmed(
    outcome: Result<RepairTransactionResult, RepairExecutionError>,
) -> Result<RepairTransactionResult, String> {
    let result = outcome.map_err(|error| error.to_string())?;
    if result.transaction.state == TransactionState::Applied
        && result.summary.applied == 1
        && result.summary.failed == 0
        && result.reverify.len() == 1
        && result.reverify[0].outcome == RepairReverifyOutcome::Verified
    {
        return Ok(result);
    }
    let reasons = result
        .transaction
        .entries
        .iter()
        .filter_map(|entry| entry.failure_reason.as_deref())
        .collect::<Vec<_>>()
        .join("; ");
    Err(format!(
        "the move was not confirmed (state {:?}) {reasons}",
        result.transaction.state
    ))
}

fn roll_back_unconfirmed(transaction: &mut RenameTransaction, journal_dir: &Path) -> String {
    if transaction.state == TransactionState::Planned {
        return "nothing was applied".into();
    }
    match rollback_repair_transaction(transaction, journal_dir, &AtomicBool::new(false)) {
        Ok(RollbackResult::FullyRolledBack) => "fully rolled back".into(),
        Ok(other) => format!("NOT fully rolled back, manual recovery required: {other:?}"),
        Err(error) => format!("NOT rolled back, manual recovery required: {error}"),
    }
}

fn snapshot(transaction: &RenameTransaction) -> RepairTransactionResult {
    RepairTransactionResult {
        transaction: transaction.clone(),
        summary: TransactionSummary::from_transaction(transaction),
        reverify: reverify_transaction(transaction),
    }
}

/// Removes only what this run created in its own stage, then the stage if it
/// is empty. A stage that holds anything unexpected is left alone.
fn discard_stage(stage: &Path) {
    let _ = fs::remove_file(stage.join(STAGED_OUTPUT));
    let _ = fs::remove_file(stage.join(RESTORED));
    let _ = fs::remove_dir_all(stage.join(TOOL_HOME));
    let _ = fs::remove_dir(stage);
}

/// The step a conversion is on, reported before the step starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecompressPhase {
    Compressing,
    ProvingRoundTrip,
    Publishing,
    MovingOriginal,
}

impl RecompressPhase {
    pub const COUNT: u64 = 4;
    /// 1-based position, for a "step n of 4" display.
    pub fn step(self) -> u64 {
        self as u64 + 1
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Compressing => "Compressing a copy",
            Self::ProvingRoundTrip => "Restoring the copy to prove it is identical",
            Self::Publishing => "Publishing the verified copy",
            Self::MovingOriginal => "Moving the original to the recoverable folder",
        }
    }
}

/// Converts, proves the byte-exact round trip, then publishes. See the module
/// documentation for the guarantees. `quarantine_root` is required only for
/// [`RecompressSourceMode::QuarantineSource`]. Cancellation is honoured
/// between phases; a running tool is bounded by its deadline.
pub fn execute_recompress(
    plan: &RecompressPlan,
    options: &RepairExecutionOptions,
    quarantine_root: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<(RecompressReceipt, RecompressTransaction), RecompressError> {
    execute_recompress_with_progress(plan, options, quarantine_root, cancel, &mut |_| {})
}

/// [`execute_recompress`], naming each phase to `progress` as it starts.
pub fn execute_recompress_with_progress(
    plan: &RecompressPlan,
    options: &RepairExecutionOptions,
    quarantine_root: Option<&Path>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(RecompressPhase),
) -> Result<(RecompressReceipt, RecompressTransaction), RecompressError> {
    check_cancel(cancel)?;
    let quarantine_root = match (plan.source_mode, quarantine_root) {
        (RecompressSourceMode::KeepSource, _) => None,
        (RecompressSourceMode::QuarantineSource, Some(root)) if root.is_absolute() => Some(root),
        (RecompressSourceMode::QuarantineSource, _) => {
            return Err(RecompressError::Refused(
                "moving the original aside needs an absolute quarantine folder".into(),
            ));
        }
    };
    // Every preflight again, against the files as they are now.
    let fresh = plan_recompress(
        &plan.source,
        &plan.destination,
        plan.route,
        &plan.tool,
        plan.source_mode,
        None,
    )?;
    if fresh.source_identity != plan.source_identity {
        return Err(RecompressError::StaleSource(plan.source.clone()));
    }
    regular_executable(&plan.tool.path).map_err(RecompressError::ToolUnavailable)?;
    let tool_sha256 = capture_identity(&plan.tool.path)
        .ok()
        .as_ref()
        .and_then(regular_sha256);
    if tool_sha256.as_deref() != Some(plan.tool.sha256.as_str()) {
        return Err(RecompressError::ToolUnavailable(
            "the converter changed since it was checked".into(),
        ));
    }
    let parent = plan
        .destination
        .parent()
        .ok_or_else(|| RecompressError::Refused("the destination has no folder".into()))?;
    let stage = tempfile::Builder::new()
        .prefix(RECOMPRESS_STAGING_PREFIX)
        .tempdir_in(parent)
        .map_err(|error| RecompressError::Refused(format!("staging folder: {error}")))?
        .keep();
    let result = convert_in_stage(plan, options, quarantine_root, cancel, &stage, progress);
    if !matches!(result, Ok(_) | Err(RecompressError::Transaction { .. })) {
        // Nothing reached the journal: the stage holds only this run's files.
        discard_stage(&stage);
    }
    result
}

fn convert_in_stage(
    plan: &RecompressPlan,
    options: &RepairExecutionOptions,
    quarantine_root: Option<&Path>,
    cancel: &AtomicBool,
    stage: &Path,
    progress: &mut dyn FnMut(RecompressPhase),
) -> Result<(RecompressReceipt, RecompressTransaction), RecompressError> {
    let io = |error: std::io::Error| RecompressError::ToolFailed(error.to_string());
    fs::create_dir(stage.join(TOOL_HOME)).map_err(io)?;
    let staged = stage.join(STAGED_OUTPUT);
    let restored = stage.join(RESTORED);
    let timeout = tool_timeout(plan.source_size);

    progress(RecompressPhase::Compressing);
    let compress = tool_args(plan.route, "compress", &plan.source, &staged);
    run(plan.tool.command(stage, &compress), timeout)
        .map_err(|detail| RecompressError::ToolFailed(format!("compress: {detail}")))?;
    check_cancel(cancel)?;
    // Durable before it is hashed: the identity that is verified, published
    // and (in quarantine mode) allowed to stand in for the original must be
    // of bytes that are on disk, not only in the page cache.
    fs::File::open(&staged)
        .and_then(|file| file.sync_all())
        .and_then(|()| fs::File::open(stage)?.sync_all())
        .map_err(|error| {
            RecompressError::ToolFailed(format!(
                "the tool's output is missing or could not be flushed to disk: {error}"
            ))
        })?;
    let staged_identity = capture_identity(&staged)
        .ok()
        .filter(|identity| identity.kind == ObjectKind::RegularFile && identity.size_bytes > 0)
        .ok_or_else(|| {
            RecompressError::ToolFailed("the tool reported success but wrote no output".into())
        })?;

    // Byte-exact round trip, before anything is published or moved.
    progress(RecompressPhase::ProvingRoundTrip);
    let restore = tool_args(plan.route, "decompress", &staged, &restored);
    run(plan.tool.command(stage, &restore), timeout)
        .map_err(|detail| RecompressError::VerificationFailed(format!("restore: {detail}")))?;
    let restored_identity = capture_identity(&restored)
        .map_err(|error| RecompressError::VerificationFailed(format!("restored copy: {error}")))?;
    let restored_sha256 = regular_sha256(&restored_identity).ok_or_else(|| {
        RecompressError::VerificationFailed("the restored copy is not a regular file".into())
    })?;
    if restored_identity.size_bytes != plan.source_size || restored_sha256 != plan.source_sha256 {
        return Err(RecompressError::VerificationFailed(format!(
            "the restored copy ({} bytes, SHA-256 {restored_sha256}) differs from the original ({} bytes, SHA-256 {})",
            restored_identity.size_bytes, plan.source_size, plan.source_sha256
        )));
    }
    fs::remove_file(&restored).map_err(io)?;
    fs::remove_dir_all(stage.join(TOOL_HOME)).map_err(io)?;
    check_cancel(cancel)?;
    // The original and the staged output are still exactly what was verified.
    revalidate(plan)?;
    if capture_identity(&staged).ok().as_ref() != Some(&staged_identity) {
        return Err(RecompressError::VerificationFailed(
            "the staged output changed after verification".into(),
        ));
    }

    progress(RecompressPhase::Publishing);
    let failed = |detail: String| RecompressError::VerificationFailed(detail);
    let mut output_tx = transaction_for(
        &format!("recompress-output-{}", now_unix()),
        plan.route.policy(),
        move_proposal(
            "recompress-output",
            &staged,
            &plan.destination,
            &staged_identity,
            "publish round-trip verified lossless recompression",
            "restored copy matches the original's size and SHA-256",
        )
        .map_err(failed)?,
    )
    .map_err(failed)?;
    let output_sha256 = regular_sha256(&staged_identity).unwrap_or_default();
    let receipt = RecompressReceipt {
        version: 1,
        policy: plan.route.policy().into(),
        source: plan.source.clone(),
        destination: plan.destination.clone(),
        source_bytes: plan.source_size,
        source_sha256: plan.source_sha256.clone(),
        output_bytes: staged_identity.size_bytes,
        output_sha256,
        restored_sha256,
        restored_bytes: restored_identity.size_bytes,
        saved_bytes: (i128::from(plan.source_size) - i128::from(staged_identity.size_bytes))
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
        tool_path: plan.tool.path.clone(),
        tool_version: plan.tool.version.clone(),
        tool_sha256: plan.tool.sha256.clone(),
        compress_argv: lossy(&compress),
        restore_argv: lossy(&restore),
        isolation: plan.tool.isolation_label().into(),
        source_mode: plan.source_mode,
        verification: "byte-exact restore verified (size and SHA-256)".into(),
        emulator_compatibility: "not tested".into(),
        transaction_id: output_tx.transaction_id.clone(),
    };
    let mut link = RecoveryLink {
        receipt: receipt.clone(),
        original_identity: plan.source_identity.clone(),
        source_quarantine_id: None,
    };
    let link_value = |link: &RecoveryLink| serde_json::to_value(link).map_err(|e| e.to_string());
    output_tx
        .unknown
        .insert(RECEIPT_KEY.into(), link_value(&link).map_err(failed)?);
    fs::create_dir_all(&options.journal_dir).map_err(io)?;

    // From here the journal owns the staged path.
    let transaction_error = |detail: String| RecompressError::Transaction {
        detail,
        recovery_directory: stage.to_path_buf(),
    };
    let mut output = match confirmed(apply_repair_transaction(&mut RepairApplyExecution {
        transaction: &mut output_tx,
        current_generation: 0,
        options,
        cancel,
    })) {
        Ok(output) => output,
        Err(detail) => {
            let rollback = roll_back_unconfirmed(&mut output_tx, &options.journal_dir);
            let detail = format!(
                "publication was not confirmed ({detail}); the original was not touched; rollback: {rollback}"
            );
            if capture_identity(&staged).ok().as_ref() == Some(&staged_identity) {
                // Provably back in (or never left) the stage: nothing to recover.
                return Err(RecompressError::VerificationFailed(detail));
            }
            return Err(transaction_error(detail));
        }
    };

    let (source_quarantine, source_cleanup) = match quarantine_root {
        None => (None, RecompressSourceCleanup::NotRequested),
        Some(root) => {
            progress(RecompressPhase::MovingOriginal);
            match quarantine_source(plan, root, options, cancel, &mut output, &mut link) {
                Ok((result, path)) => (Some(result), RecompressSourceCleanup::Quarantined(path)),
                Err((detail, unresolved)) => {
                    let source_restored = capture_identity(&plan.source)
                        .is_ok_and(|identity| same_content(&plan.source_identity, &identity));
                    (
                        unresolved
                            .filter(|_| !source_restored)
                            .map(|unresolved| *unresolved),
                        RecompressSourceCleanup::QuarantineFailed {
                            detail,
                            source_restored,
                        },
                    )
                }
            }
        }
    };
    Ok((
        receipt,
        RecompressTransaction {
            output,
            source_quarantine,
            source_cleanup,
            undo_leftover: None,
            staged_path: staged,
        },
    ))
}

type QuarantineFailure = (String, Option<Box<RepairTransactionResult>>);

/// Moves the reviewed original into quarantine with its own journal, linked
/// both ways before the move so a restart can still pair them.
fn quarantine_source(
    plan: &RecompressPlan,
    root: &Path,
    options: &RepairExecutionOptions,
    cancel: &AtomicBool,
    output: &mut RepairTransactionResult,
    link: &mut RecoveryLink,
) -> Result<(RepairTransactionResult, PathBuf), QuarantineFailure> {
    let untouched = |detail: String| -> QuarantineFailure {
        (
            format!("the original was not moved ({detail}); it is still in place"),
            None,
        )
    };
    let directory = root
        .join(RECOMPRESS_QUARANTINE_SUBDIR)
        .join(&plan.source_sha256[..16]);
    fs::create_dir_all(&directory).map_err(|error| untouched(error.to_string()))?;
    if !safe_parent(&directory) {
        return Err(untouched(
            "the quarantine folder path contains a link".into(),
        ));
    }
    let name = plan
        .source
        .file_name()
        .ok_or_else(|| untouched("the original has no file name".into()))?;
    let target = directory.join(name);
    let mut tx = transaction_for(
        &format!("recompress-source-{}", now_unix()),
        plan.route.policy(),
        move_proposal(
            "recompress-source",
            &plan.source,
            &target,
            &plan.source_identity,
            "move the original aside after verified lossless recompression",
            "verified lossless recompression published",
        )
        .map_err(untouched)?,
    )
    .map_err(untouched)?;
    tx.unknown.insert(
        OUTPUT_ID_KEY.into(),
        output.transaction.transaction_id.clone().into(),
    );
    link.source_quarantine_id = Some(tx.transaction_id.clone());
    // Pairing must survive a restart BEFORE the original moves.
    write_journal(&options.journal_dir, &tx).map_err(|error| untouched(error.to_string()))?;
    output.transaction.unknown.insert(
        RECEIPT_KEY.into(),
        serde_json::to_value(&*link).map_err(|error| untouched(error.to_string()))?,
    );
    write_journal(&options.journal_dir, &output.transaction)
        .map_err(|error| untouched(error.to_string()))?;
    let outcome = apply_repair_transaction(&mut RepairApplyExecution {
        transaction: &mut tx,
        current_generation: 0,
        options,
        cancel,
    });
    match confirmed(outcome) {
        Ok(result) => Ok((result, target)),
        Err(detail) => {
            let rollback = roll_back_unconfirmed(&mut tx, &options.journal_dir);
            Err((
                format!("the original could not be moved aside ({detail}); rollback: {rollback}"),
                Some(Box::new(snapshot(&tx))),
            ))
        }
    }
}

fn recovery_link(transaction: &RenameTransaction) -> Result<Option<RecoveryLink>, String> {
    transaction
        .unknown
        .get(RECEIPT_KEY)
        .map(|value| {
            serde_json::from_value::<RecoveryLink>(value.clone())
                .map_err(|error| format!("unreadable recompression receipt: {error}"))
        })
        .transpose()
}

/// Whether a journal is the output half of a lossless recompression. Its Undo
/// must go through [`rollback_recompress`], which restores the original first.
pub fn is_lossless_recompress_output(transaction: &RenameTransaction) -> bool {
    transaction.unknown.contains_key(RECEIPT_KEY)
}

/// For the second journal of a conversion (the original's move into the
/// recoverable folder): the id of the output journal it belongs to. History
/// shows the pair as one conversion with one Undo.
pub fn recompress_output_id_of(transaction: &RenameTransaction) -> Option<&str> {
    transaction
        .unknown
        .get(OUTPUT_ID_KEY)
        .and_then(serde_json::Value::as_str)
}

/// The receipt stored in an output journal, if it is one.
pub fn receipt_of(transaction: &RenameTransaction) -> Option<RecompressReceipt> {
    recovery_link(transaction)
        .ok()
        .flatten()
        .map(|link| link.receipt)
}

fn read_transaction(journal_dir: &Path, id: &str) -> Result<RenameTransaction, String> {
    let path = journal_path(journal_dir, id).ok_or("unsafe transaction id")?;
    read_journal(&path).map_err(|error| error.to_string())
}

/// Reloads a conversion from its journals after a restart. Read-only.
pub fn load_recompress_transaction(
    journal_dir: &Path,
    output_id: &str,
) -> Result<RecompressTransaction, String> {
    let output = read_transaction(journal_dir, output_id)?;
    let link = recovery_link(&output)?.ok_or("not a lossless recompression journal")?;
    if output.entries.len() != 1 {
        return Err("not a single-output recompression journal".into());
    }
    let source_quarantine = match &link.source_quarantine_id {
        None => None,
        Some(id) => {
            let source = read_transaction(journal_dir, id)?;
            let paired = source.unknown.get(OUTPUT_ID_KEY).and_then(|v| v.as_str())
                == Some(output.transaction_id.as_str());
            if !paired || source.entries.len() != 1 {
                return Err("the original's journal is not paired with this conversion".into());
            }
            Some(snapshot(&source))
        }
    };
    let source_cleanup = match &source_quarantine {
        Some(source) if source.transaction.state == TransactionState::Applied => {
            RecompressSourceCleanup::Quarantined(
                source.transaction.entries[0].destination_path.clone(),
            )
        }
        _ => RecompressSourceCleanup::NotRequested,
    };
    Ok(RecompressTransaction {
        staged_path: output.entries[0].source_path.clone(),
        output: snapshot(&output),
        source_quarantine,
        source_cleanup,
        undo_leftover: None,
    })
}

/// Undo. Puts the original back first (when it was moved), proves its content
/// at its reviewed path, and only then withdraws the published output. When
/// the original cannot be proven the verified output is kept.
pub fn rollback_recompress(
    transaction: &mut RecompressTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
) -> Result<RollbackResult, String> {
    let link = recovery_link(&transaction.output.transaction)?
        .ok_or("this conversion has no recovery proof; the verified output is kept")?;
    if transaction.source_quarantine.is_none()
        && let Some(id) = &link.source_quarantine_id
    {
        // A quarantine that failed and was put back is not kept in memory,
        // but its journal exists and names what (if anything) is still moved.
        let source = read_transaction(journal_dir, id)
            .map_err(|error| format!("{error}; the verified output is kept"))?;
        transaction.source_quarantine = Some(snapshot(&source));
    }
    if let Some(source) = transaction.source_quarantine.as_mut()
        // A journal that never left `Planned` moved nothing.
        && source.transaction.state != TransactionState::Planned
    {
        let outcome = rollback_repair_transaction(&mut source.transaction, journal_dir, cancel);
        *source = snapshot(&source.transaction);
        match outcome? {
            RollbackResult::FullyRolledBack => {}
            incomplete => return Ok(incomplete),
        }
    }
    let original_proven = capture_identity(&link.receipt.source)
        .is_ok_and(|identity| same_content(&link.original_identity, &identity));
    if !original_proven {
        return Err(
            "the original is not proven back at its reviewed path; the verified output is kept, manual recovery required"
                .into(),
        );
    }
    let outcome =
        rollback_repair_transaction(&mut transaction.output.transaction, journal_dir, cancel);
    transaction.output = snapshot(&transaction.output.transaction);
    let result = outcome?;
    if result == RollbackResult::FullyRolledBack {
        transaction.source_cleanup = RecompressSourceCleanup::NotRequested;
        let expected = transaction
            .output
            .transaction
            .entries
            .first()
            .map(|entry| &entry.identity);
        transaction.undo_leftover = remove_withdrawn_output(&transaction.staged_path, expected);
    }
    Ok(result)
}

/// After a full Undo the withdrawn RVZ is back in its staging folder. It is
/// derived data and the original is proven, so it is removed, but only what
/// was proven: the one file whose identity the journal recorded, in a folder
/// carrying this module's staging prefix, and then the folder itself only if
/// that left it empty. Anything else stays and is reported.
fn remove_withdrawn_output(staged: &Path, expected: Option<&ObjectIdentity>) -> Option<String> {
    let stage = staged.parent()?;
    let ours = stage.file_name().is_some_and(|name| {
        name.to_string_lossy()
            .starts_with(RECOMPRESS_STAGING_PREFIX)
    }) && staged.file_name().is_some_and(|name| name == STAGED_OUTPUT);
    if !ours {
        return Some(format!(
            "{} is not in an EmuWiz staging folder, so it was left in place",
            staged.display()
        ));
    }
    match capture_identity(staged) {
        Ok(identity) if Some(&identity) == expected => {}
        // Already gone (an earlier Undo removed it): nothing is left over.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        _ => {
            return Some(format!(
                "{} is not the file this conversion published, so it was left in place",
                staged.display()
            ));
        }
    }
    if let Err(error) = fs::remove_file(staged) {
        return Some(format!(
            "{} could not be removed: {error}",
            staged.display()
        ));
    }
    fs::remove_dir(stage).err().map(|error| {
        format!(
            "the staging folder {} holds other files and was left in place ({error})",
            stage.display()
        )
    })
}

/// Undo for an output journal by id, for History and the command line: loads
/// the pairing from the journals, restores and proves the original, then
/// withdraws the output. Never falls back to a plain journal rollback.
pub fn rollback_output_journal(
    journal_dir: &Path,
    output_id: &str,
    cancel: &AtomicBool,
) -> Result<crate::dat::rename_apply::RollbackOutcome, String> {
    let mut conversion = load_recompress_transaction(journal_dir, output_id)?;
    let result = rollback_recompress(&mut conversion, journal_dir, cancel)?;
    Ok(crate::dat::rename_apply::RollbackOutcome {
        result,
        transaction: conversion.output.transaction,
    })
}

/// Whether the sandbox launcher can start a network-less, read-only run on
/// this computer (some containers forbid the namespaces it needs).
pub fn sandbox_usable() -> bool {
    Command::new(REVIEWED_BWRAP_PATH)
        .args(["--ro-bind", "/", "/", "--unshare-net", "--unshare-pid"])
        .arg("/bin/true")
        .env_clear()
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success())
}

/// One row of a "what could be saved" preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecompressCandidate {
    pub path: PathBuf,
    pub route: RecompressRoute,
    pub size_bytes: u64,
}

/// A library-wide preview. The saving is unknown until a file is converted:
/// RVZ ratios range from a few percent to over 95%, so only the total size of
/// the convertible originals is reported, and it is an upper bound.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecompressPreview {
    pub candidates: Vec<RecompressCandidate>,
    pub candidate_bytes: u64,
    /// Files skipped, with the reason (links, remote-backed, not a disc).
    pub skipped: Vec<(PathBuf, String)>,
}

/// Classifies already-listed local files by reading metadata and 32 header
/// bytes each. Never hashes, never follows links, never opens a file on a
/// network or FUSE mount, and never lists a directory itself.
pub fn preview_recompress(paths: &[PathBuf]) -> RecompressPreview {
    let mut preview = RecompressPreview::default();
    for path in paths {
        let skip = |reason: &str| (path.clone(), reason.to_string());
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        if !matches!(extension.as_deref(), Some("iso" | "gcm")) {
            continue;
        }
        if in_recoverable_folder(path) {
            preview
                .skipped
                .push(skip("an original kept in EmuWiz's recoverable folder"));
            continue;
        }
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => metadata,
            _ => {
                preview.skipped.push(skip("not a regular file"));
                continue;
            }
        };
        if let Some(reason) = remote_backed(path) {
            preview.skipped.push(skip(reason));
            continue;
        }
        let mut header = [0u8; 0x20];
        let route = fs::File::open(path)
            .and_then(|mut file| file.read_exact(&mut header))
            .ok()
            .and_then(|()| RecompressRoute::detect(&header))
            .filter(|route| {
                extension
                    .as_deref()
                    .is_some_and(|ext| route.source_extensions().contains(&ext))
            });
        match route {
            Some(route) => {
                preview.candidate_bytes = preview.candidate_bytes.saturating_add(metadata.len());
                preview.candidates.push(RecompressCandidate {
                    path: path.clone(),
                    route,
                    size_bytes: metadata.len(),
                });
            }
            None => preview
                .skipped
                .push(skip("not a GameCube or Wii disc image")),
        }
    }
    preview
}

#[cfg(test)]
mod tests;
