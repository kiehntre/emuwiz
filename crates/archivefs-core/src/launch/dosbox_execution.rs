//! Native DOSBox / DOSBox Staging launch preflight and execution.
//!
//! This is the smallest sibling adapter that spawns an already-built
//! [`DosBoxCommand`]. It adds no planning of its own: preflight re-validates
//! the exact binding and the verified config the readiness step already
//! selected, rebuilds the plan through the unchanged
//! [`build_dosbox_command_plan`], and refuses unless that plan is
//! blocker-free with a command. Spawning delegates to the shared
//! [`crate::launch::process_spawn`] watcher.
//!
//! # What this module never does
//!
//! - It never lets the config choose the command. The `[autoexec]` section is
//!   read only by [`crate::launch::dosbox_autoexec`], which reviews it and
//!   mints an approval; preflight refuses unless a fresh review matches that
//!   approval. The argv is still only the executable, the literal `-conf`
//!   flag and the verified `dosbox.conf` path. It never selects an
//!   EXE/COM/BAT itself, never synthesizes `mount`/`imgmount`/`boot`/`cd`
//!   arguments, and never rewrites `dosbox.conf` or any game file.
//! - It never runs a shell: the process is spawned via
//!   [`std::process::Command::new`] + `.args(..)` +
//!   `.current_dir(..)` (see [`crate::launch::process_spawn::spawn_watched_process`]),
//!   never `sh -c` and never one concatenated command string. The one
//!   exception is a linked game folder, whose writable layer is mounted by a
//!   fixed, constant script before the sandbox; see "A linked game folder" in
//!   [`crate::launch::dosbox_sandbox`].
//! - It never performs a fresh `PATH` search for the executable - it
//!   revalidates the exact path the planner already chose, so discovery and
//!   execution cannot drift apart.
//! - It never adds a timeout, kill, relaunch, or "the game booted" claim: a
//!   successful spawn only means a process started.

use std::path::{Path, PathBuf};

use crate::launch::dosbox_autoexec::{DosBoxStartApproval, review_dosbox_game_directory};
use crate::launch::dosbox_command::{
    DosBoxCommand, DosBoxConfigStatus, DosBoxVariant, build_dosbox_command_plan,
    discover_dosbox_config, resolve_dosbox_native_launch_binding_at,
};
use crate::launch::dosbox_folder_copy;
use crate::launch::dosbox_overlay::{
    GameOverlay, OverlayStore, RealFolder, changes_replace_reviewed_file,
};
use crate::launch::dosbox_sandbox::{
    BWRAP_PATH, DosBoxHostAccess, DosBoxSandboxError, OverlayMechanism, probe_overlay_mechanism,
    probe_sandbox, sandboxed_command, sandboxed_overlay_command_by,
};
use crate::launch::dosbox_target::DosBoxLaunchIdentity;
use crate::launch::linked_content::{LaunchContent, resolve_launch_content};
use crate::launch::process_spawn::{self, WatchedProcess};
use crate::safe_read::TrustedRoots;

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/// The immutable set of already-authorized facts identifying exactly which
/// DOSBox launch the user approved at readiness time. None of it is ever
/// passed to a shell or used to build argv directly - every field only
/// selects what preflight must revalidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DosBoxLaunchRequest {
    /// The absolute DOS game directory (also the launch working directory).
    pub game_directory: PathBuf,
    /// Canonical identity supplied by an existing caller, or a distinct
    /// user-approved local target. The latter is revalidated against the fresh
    /// review before adapting it to the unchanged DOS-only command planner.
    pub identity: DosBoxLaunchIdentity,
    /// The exact DOSBox executable the readiness step selected - revalidated
    /// at this path, never re-discovered.
    pub expected_executable: PathBuf,
    /// The DOSBox family the readiness step selected.
    pub expected_variant: DosBoxVariant,
    /// The verified `dosbox.conf` path the readiness step selected - the
    /// freshly re-discovered config must still resolve `Verified` at exactly
    /// this path.
    pub expected_config_path: PathBuf,
    /// The explicit approval the user gave to the reviewed start command.
    /// Preflight re-reviews the folder and refuses unless every approved fact
    /// (config bytes, start command, start file, folder identity) still holds.
    pub approval: DosBoxStartApproval,
    /// The display and audio grants the sandboxed process receives, and
    /// nothing else. Use [`DosBoxHostAccess::from_session_environment`] for a
    /// normal desktop launch.
    pub host_access: DosBoxHostAccess,
    /// Present when the game folder is linked into the library. Then
    /// `game_directory` is the real folder the link leads to, which is never
    /// made writable: DOSBox gets a merged view with the game's own folder of
    /// changes on top ([`crate::launch::dosbox_overlay`]).
    pub linked: Option<LinkedDosBoxGame>,
}

/// A DOS game folder reached through a link, as the shared link gate
/// resolved it when Play was offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedDosBoxGame {
    /// `row` is the game folder's path in the library, `real` the folder it
    /// really is.
    pub folder: LaunchContent,
}

/// Finds the game folder of a library row that is reached through a link: the
/// row itself or a folder above it (at most
/// [`crate::launch::dosbox_autoexec::MAX_GAME_DIRECTORY_ASCENT`] up) that the
/// shared link gate accepts and whose real folder carries a usable
/// `dosbox.conf`. `Ok(None)` when no link is involved or no such folder is
/// found; `Err` is a plain reason (the link leads nowhere, or leaves what may
/// be used). Only reads.
pub fn locate_linked_dosbox_game(row: &Path) -> Result<Option<LinkedDosBoxGame>, String> {
    let selected = resolve_launch_content(row)?;
    if !selected.linked() {
        return Ok(None);
    }
    let mut candidate = row.to_path_buf();
    let mut content = selected;
    for _ in 0..=crate::launch::dosbox_autoexec::MAX_GAME_DIRECTORY_ASCENT {
        if std::fs::symlink_metadata(&content.real).is_ok_and(|metadata| metadata.is_dir())
            && discover_dosbox_config(&content.real, &TrustedRoots::none()).is_verified()
        {
            return Ok(Some(LinkedDosBoxGame { folder: content }));
        }
        let Some(parent) = candidate.parent() else {
            break;
        };
        candidate = parent.to_path_buf();
        content = resolve_launch_content(&candidate)?;
        if !content.linked() {
            // Above the link: a single linked file, not a linked game folder.
            return Err(format!(
                "{} is a link to one file. A DOS game needs its whole folder: link the folder \
                 that holds its dosbox.conf instead",
                row.display()
            ));
        }
    }
    Ok(None)
}

/// The game's folder of kept changes when it has one already. Read-only:
/// nothing is created.
pub fn linked_dosbox_changes(
    linked: &LinkedDosBoxGame,
    config_sha256: &str,
) -> Result<Option<GameOverlay>, String> {
    let store = OverlayStore::in_data_dir()?;
    let real = RealFolder::inspect(&linked.folder.real)?;
    Ok(store.existing(&linked.folder.row, &real, config_sha256))
}

/// Proves, without touching the game or its kept changes, that this computer
/// can give `linked` its private writable layer: the whole chain is run once
/// with `true` over throw-away folders in EmuWiz's data folder, with the real
/// game folder as the read-only lower layer. `Err` is a plain reason.
pub fn probe_linked_dosbox(linked: &LinkedDosBoxGame, bwrap: &Path) -> Result<(), String> {
    probe_linked_dosbox_in(linked, &OverlayStore::in_data_dir()?, bwrap)
}

pub fn probe_linked_dosbox_in(
    linked: &LinkedDosBoxGame,
    store: &OverlayStore,
    bwrap: &Path,
) -> Result<(), String> {
    linked_dosbox_mechanism_in(linked, store, bwrap).map(|_| ())
}

/// How this computer can give `linked` its private writable layer now:
/// bubblewrap's own overlay where the installed bubblewrap and the kernel
/// allow it, else the mount step in front of bubblewrap. Found by trying
/// each over throw-away folders, never from a system or version name. `Err`
/// is a plain reason: neither works here.
pub fn linked_dosbox_mechanism_in(
    linked: &LinkedDosBoxGame,
    store: &OverlayStore,
    bwrap: &Path,
) -> Result<OverlayMechanism, String> {
    let probe = store.probe_folders(&linked.folder.real)?;
    probe_overlay_mechanism(bwrap, &probe.mount).map_err(|error| error.detail().to_owned())
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DosBoxLaunchPreflightErrorKind {
    /// The game directory is not an absolute path.
    GameDirectoryNotAbsolute,
    /// The game directory does not exist or could not be inspected.
    GameDirectoryNotFound,
    /// The game directory is a symlink.
    GameDirectoryIsSymlink,
    /// The game directory is not a directory.
    GameDirectoryNotDirectory,
    /// The expected executable is gone, is a symlink, is not a regular
    /// file, or is no longer executable.
    ExecutableUnavailable,
    /// The freshly re-discovered `dosbox.conf` is missing, malformed, or has
    /// no `[autoexec]` section.
    ConfigNotVerified,
    /// A verified config was found, but not at the authorized path - it was
    /// moved, replaced, or a different file now answers to `dosbox.conf`.
    ConfigPathDrift,
    /// The game folder was replaced since the user approved it.
    GameDirectoryChanged,
    /// The `[autoexec]` review found a problem: an unsafe mount, a line that
    /// is not reviewed, or a missing, unusable or ambiguous start command.
    AutoexecUnsafe,
    /// The config, start command or start file changed since approval.
    StartCommandNotApproved,
    /// The rebuilt command plan reported one or more blockers.
    CommandBlocked,
    /// The rebuilt command plan produced no command.
    CommandMissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DosBoxLaunchPreflightError {
    pub kind: DosBoxLaunchPreflightErrorKind,
    pub detail: String,
}

fn error(
    kind: DosBoxLaunchPreflightErrorKind,
    detail: impl Into<String>,
) -> DosBoxLaunchPreflightError {
    DosBoxLaunchPreflightError {
        kind,
        detail: detail.into(),
    }
}

#[derive(Debug)]
pub enum DosBoxLaunchSpawnError {
    Spawn(std::io::Error),
    /// The OS sandbox is unavailable or a grant was refused. DOSBox was not
    /// started, and there is no unsandboxed fallback.
    Sandbox(DosBoxSandboxError),
}

#[derive(Debug)]
pub enum DosBoxLaunchExecutionError {
    Preflight(DosBoxLaunchPreflightError),
    Spawn(DosBoxLaunchSpawnError),
    /// A linked game could not be given its private writable layer, or its
    /// link no longer leads where it did. A plain reason; nothing was started
    /// and neither the original nor the kept changes were touched.
    Linked(String),
}

impl From<DosBoxLaunchPreflightError> for DosBoxLaunchExecutionError {
    fn from(value: DosBoxLaunchPreflightError) -> Self {
        Self::Preflight(value)
    }
}

impl From<DosBoxLaunchSpawnError> for DosBoxLaunchExecutionError {
    fn from(value: DosBoxLaunchSpawnError) -> Self {
        Self::Spawn(value)
    }
}

// ---------------------------------------------------------------------------
// Preflight
// ---------------------------------------------------------------------------

/// Revalidates the game directory, the exact executable binding, and the
/// verified config, then rebuilds and checks the DOSBox command plan.
/// Returns the command that may be spawned, or fails closed.
///
/// No `PATH` search happens here; the executable is checked at exactly
/// [`DosBoxLaunchRequest::expected_executable`]. The config is re-inspected
/// only structurally (via the unchanged [`discover_dosbox_config`]), never
/// interpreted.
pub fn preflight_dosbox_launch(
    request: &DosBoxLaunchRequest,
) -> Result<DosBoxCommand, DosBoxLaunchPreflightError> {
    let game_directory = &request.game_directory;
    if !game_directory.is_absolute() {
        return Err(error(
            DosBoxLaunchPreflightErrorKind::GameDirectoryNotAbsolute,
            "the DOS game directory must be an absolute path",
        ));
    }
    let metadata = std::fs::symlink_metadata(game_directory).map_err(|io_error| {
        error(
            DosBoxLaunchPreflightErrorKind::GameDirectoryNotFound,
            format!("game directory is unavailable: {io_error}"),
        )
    })?;
    if metadata.file_type().is_symlink() {
        return Err(error(
            DosBoxLaunchPreflightErrorKind::GameDirectoryIsSymlink,
            "the DOS game directory is a symlink",
        ));
    }
    if !metadata.is_dir() {
        return Err(error(
            DosBoxLaunchPreflightErrorKind::GameDirectoryNotDirectory,
            "the DOS launch input is not a directory",
        ));
    }

    // Revalidate the EXACT executable the planner already chose - no new
    // PATH search, so discovery and execution cannot drift apart.
    let binding = resolve_dosbox_native_launch_binding_at(
        &request.expected_executable,
        request.expected_variant,
    )
    .map_err(|refusal| {
        error(
            DosBoxLaunchPreflightErrorKind::ExecutableUnavailable,
            refusal.detail(),
        )
    })?;

    // Re-discover the config structurally. This never reads the meaning of
    // any [autoexec] line - it only re-confirms the file still parses as a
    // DOSBox config with an [autoexec] section.
    let config_status = discover_dosbox_config(game_directory, &TrustedRoots::none());
    let DosBoxConfigStatus::Verified { config_path, .. } = &config_status else {
        return Err(error(
            DosBoxLaunchPreflightErrorKind::ConfigNotVerified,
            "no verified dosbox.conf ([autoexec] section) is present in the game directory",
        ));
    };
    if config_path != &request.expected_config_path {
        return Err(error(
            DosBoxLaunchPreflightErrorKind::ConfigPathDrift,
            "the verified dosbox.conf is not the one authorized at readiness time",
        ));
    }

    // Re-review the `[autoexec]` section and compare it with what the user
    // approved. The review only reads; nothing in the folder is run.
    let review = review_dosbox_game_directory(game_directory).map_err(|problem| {
        error(
            DosBoxLaunchPreflightErrorKind::AutoexecUnsafe,
            problem.explanation(),
        )
    })?;
    if !review.problems.is_empty() || review.start.is_none() {
        return Err(error(
            DosBoxLaunchPreflightErrorKind::AutoexecUnsafe,
            review
                .problems
                .iter()
                .map(|problem| problem.explanation())
                .collect::<Vec<_>>()
                .join(" "),
        ));
    }
    if let Err(mismatch) = request.approval.matches(&review) {
        let kind = match mismatch {
            crate::launch::dosbox_autoexec::ApprovalMismatch::GameDirectory => {
                DosBoxLaunchPreflightErrorKind::GameDirectoryChanged
            }
            _ => DosBoxLaunchPreflightErrorKind::StartCommandNotApproved,
        };
        return Err(error(kind, mismatch.describe()));
    }

    let identity = match &request.identity {
        DosBoxLaunchIdentity::Canonical(identity) => identity.clone(),
        DosBoxLaunchIdentity::UserApproved(target) => {
            if !target.matches(&review) || target.approval() != &request.approval {
                return Err(error(
                    DosBoxLaunchPreflightErrorKind::StartCommandNotApproved,
                    "the user-approved folder or start target changed; review and approve again",
                ));
            }
            target.planner_identity()
        }
    };
    let plan = build_dosbox_command_plan(&identity, game_directory, &config_status, &Ok(binding));
    if !plan.blockers.is_empty() {
        return Err(error(
            DosBoxLaunchPreflightErrorKind::CommandBlocked,
            format!(
                "DOSBox command plan reported {} blocker(s)",
                plan.blockers.len()
            ),
        ));
    }
    plan.command.ok_or_else(|| {
        error(
            DosBoxLaunchPreflightErrorKind::CommandMissing,
            "DOSBox command plan produced no command",
        )
    })
}

// ---------------------------------------------------------------------------
// Spawn
// ---------------------------------------------------------------------------

pub use crate::launch::process_spawn::ProcessExitReport as DosBoxLaunchExitReport;

/// A spawned, still-owned DOSBox process. Never automatically killed, timed
/// out, or relaunched - the caller owns it for as long as the user wants it
/// running. A running process is not proof the game booted.
pub struct LaunchedDosBoxProcess {
    pub pid: u32,
    pub command: DosBoxCommand,
    watched: WatchedProcess,
}

impl LaunchedDosBoxProcess {
    pub fn poll(&mut self) -> Option<&DosBoxLaunchExitReport> {
        self.watched.poll()
    }

    pub fn is_running(&self) -> bool {
        self.watched.is_running()
    }
}

/// Spawns the DOSBox command inside the OS sandbox
/// ([`crate::launch::dosbox_sandbox`]): `bwrap <fixed sandbox flags> --
/// <executable> -conf <config path>`, game folder as working directory, direct
/// argv through the shared watcher, no shell, all inherited descriptors closed,
/// no timeout. The sandbox is probed first; if it is unavailable nothing is
/// started. There is no unsandboxed path.
pub fn spawn_dosbox(
    command: DosBoxCommand,
    access: &DosBoxHostAccess,
) -> Result<LaunchedDosBoxProcess, DosBoxLaunchSpawnError> {
    spawn_dosbox_with_bwrap(command, access, std::path::Path::new(BWRAP_PATH))
}

pub(crate) fn spawn_dosbox_with_bwrap(
    command: DosBoxCommand,
    access: &DosBoxHostAccess,
    bwrap: &std::path::Path,
) -> Result<LaunchedDosBoxProcess, DosBoxLaunchSpawnError> {
    probe_sandbox(bwrap).map_err(DosBoxLaunchSpawnError::Sandbox)?;
    let prepared =
        sandboxed_command(&command, access, bwrap).map_err(DosBoxLaunchSpawnError::Sandbox)?;
    let watched = process_spawn::spawn_watched_process_closing_fds(&prepared)
        .map_err(DosBoxLaunchSpawnError::Spawn)?;
    Ok(LaunchedDosBoxProcess {
        pid: watched.pid,
        command,
        watched,
    })
}

/// Preflight then spawn, in one call.
pub fn preflight_and_launch_dosbox(
    request: &DosBoxLaunchRequest,
) -> Result<LaunchedDosBoxProcess, DosBoxLaunchExecutionError> {
    match &request.linked {
        None => Ok(spawn_dosbox(
            preflight_dosbox_launch(request)?,
            &request.host_access,
        )?),
        Some(linked) => {
            let store = OverlayStore::in_data_dir().map_err(DosBoxLaunchExecutionError::Linked)?;
            launch_linked_dosbox_in(request, linked, &store, Path::new(BWRAP_PATH))
        }
    }
}

/// A linked game: every check of an ordinary start, on the real folder, and
/// then, in this order and stopping at the first refusal:
///
/// 1. the link is resolved again by the shared link gate and must lead to
///    exactly what was offered (an unavailable link stops here: nothing is
///    created, mounted or written, and the kept changes are not opened);
/// 2. the sandbox is probed, and the way to layer the changes is chosen by
///    trying each over throw-away folders (bubblewrap's own overlay, then the
///    mount step);
/// 3. the game's own layer is found (or brought over, or made);
/// 4. the kept changes must not replace the reviewed `dosbox.conf` or start
///    program;
/// 5. DOSBox starts in the sandbox over the merged view.
pub(crate) fn launch_linked_dosbox_in(
    request: &DosBoxLaunchRequest,
    linked: &LinkedDosBoxGame,
    store: &OverlayStore,
    bwrap: &Path,
) -> Result<LaunchedDosBoxProcess, DosBoxLaunchExecutionError> {
    let refused = DosBoxLaunchExecutionError::Linked;
    let now = resolve_launch_content(&linked.folder.row).map_err(|reason| {
        refused(format!(
            "the linked game folder {} cannot be used: {reason}",
            linked.folder.row.display()
        ))
    })?;
    if now != linked.folder || now.real != request.game_directory {
        return Err(refused(format!(
            "the linked game folder {} changed or now leads somewhere else; check again",
            linked.folder.row.display()
        )));
    }
    let command = preflight_dosbox_launch(request)?;
    probe_sandbox(bwrap).map_err(DosBoxLaunchSpawnError::Sandbox)?;
    let real = RealFolder::inspect(&now.real).map_err(refused)?;
    // A game that already has EmuWiz's kept copy of its folder stays on it.
    let existing = store.existing(&now.row, &real, &request.approval.config_sha256);
    let kept_copy = existing.as_ref().and_then(dosbox_folder_copy::kept_copy);
    let mechanism = match &kept_copy {
        Some(_) => OverlayMechanism::FolderCopy,
        None => linked_dosbox_mechanism_in(linked, store, bwrap).map_err(|reason| {
            // Saves that are in a layer are never moved to a copy.
            if existing.as_ref().is_some_and(GameOverlay::has_changes) {
                refused(reason)
            } else {
                refused(format!(
                    "{}. {}",
                    reason.trim_end_matches('.'),
                    dosbox_folder_copy::HOW_TO
                ))
            }
        })?,
    };
    let overlay = store
        .open(&now.row, &real, &request.approval.config_sha256)
        .map_err(refused)?;
    // Opening can bring the game's kept folder over to this library path (the
    // same game folder reached through a renamed or second link), so the copy
    // found before opening may no longer be where it was. Use the opened one.
    let kept_copy = match kept_copy {
        Some(_) => Some(dosbox_folder_copy::kept_copy(&overlay).ok_or_else(|| {
            refused(
                "this game's kept copy could not be found after it was brought over to this \
                 library path; nothing was started"
                    .to_string(),
            )
        })?),
        None => None,
    };
    let reviewed = [
        request.approval.config_path.as_path(),
        request.approval.start_file.as_path(),
    ];
    let mount = match kept_copy {
        Some(copy) => {
            if let Some(reason) =
                dosbox_folder_copy::copy_replaces_reviewed_file(&copy, &real.path, &reviewed)
            {
                return Err(refused(reason));
            }
            crate::launch::dosbox_overlay::OverlayMount {
                merged: copy,
                ..overlay.mount.clone()
            }
        }
        None => {
            if let Some(reason) = changes_replace_reviewed_file(&overlay, &reviewed) {
                return Err(refused(reason));
            }
            overlay.note_mechanism(mechanism.word()).map_err(refused)?;
            overlay.mount.clone()
        }
    };
    let prepared =
        sandboxed_overlay_command_by(&command, &request.host_access, bwrap, &mount, mechanism)
            .map_err(DosBoxLaunchSpawnError::Sandbox)?;
    let watched = process_spawn::spawn_watched_process_closing_fds(&prepared)
        .map_err(DosBoxLaunchSpawnError::Spawn)?;
    Ok(LaunchedDosBoxProcess {
        pid: watched.pid,
        command,
        watched,
    })
}

#[cfg(test)]
mod tests;
