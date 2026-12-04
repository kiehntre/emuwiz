//! Play history: what EmuWiz itself started, when, on which emulator, and
//! how it ended. Local only: nothing here talks to the network.
//!
//! There is no second recorder. Play history **is** the play-session journal
//! ([`super::session`]): one record per launch Blue starts, kept in
//! `<save-continuity>/sessions/`. This module adds what a person needs to own
//! that record:
//!
//! - **An on/off switch.** Recording is on unless the person switched it off.
//!   Off is the presence of one empty file, [`RECORDING_OFF_MARKER`], in the
//!   save-continuity folder, so switching is one atomic create or remove and
//!   older EmuWiz builds, which do not know the file, are unaffected by it.
//!   While it is off, [`super::session::SessionJournal::request`] refuses to
//!   start a record, so nothing new is written by any caller.
//! - **Clearing.** [`PlayHistory::clear`] removes the journal's own records
//!   and nothing else: only regular files in `sessions/` with a record's
//!   exact name, never a link, a folder or a file of another name, and never
//!   a session whose record says it is still open (a game running now). Each file is first
//!   renamed, without replacing anything, to a private staging name inside
//!   the same folder and only removed if it is still the very file that was
//!   examined. The switch is kept.
//! - **A bound.** [`PlayHistory::trim`] keeps the newest
//!   [`PlayHistoryLimits::max_records`] records within
//!   [`PlayHistoryLimits::max_bytes`], removing the oldest finished ones
//!   first by the same route. The journal calls it after each new record.
//! - **A reader.** [`PlayHistory::recent`] and [`PlayHistory::recently_played`]
//!   give a plain view of each launch for History, Home and the CLI. They
//!   read only; a damaged or partly written file is skipped, never fatal.
//!
//! Clearing loses the facts the save-continuity status takes from the last
//! session ([`super::session::preceding_session`]); that status then says
//! "not known", never "clean".

use super::session::{SessionRecord, SessionState, read_recorded_sessions};
use super::{ContinuityError, io};
use crate::patch_manager::anchored_fs::{DirectoryHandle, DirectoryIdentity, EntryKind};
use serde::Serialize;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Present in the save-continuity folder when the person switched play
/// history off. Its presence is the whole preference.
pub const RECORDING_OFF_MARKER: &str = "play-history-off";
/// What [`super::session::SessionJournal::request`] says while it is off.
pub const RECORDING_OFF: &str = "play history is switched off";
const SESSIONS: &str = "sessions";
const OPEN_LIST: &str = "sessions-open";
/// Private name a record is given in `sessions/` just before it is removed.
const STAGED_PREFIX: &str = ".clearing-";
/// A record file larger than this is not read; it is not a record EmuWiz
/// wrote and counts as damaged.
const MAX_RECORD_BYTES: u64 = 8 * 1024 * 1024;

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayHistoryLimits {
    pub max_records: usize,
    pub max_bytes: u64,
}

impl Default for PlayHistoryLimits {
    fn default() -> Self {
        // The save-continuity status looks at the newest 500 sessions; keep
        // comfortably more than that.
        Self {
            max_records: 1000,
            max_bytes: 32 * 1024 * 1024,
        }
    }
}

/// How one launch went, as far as EmuWiz saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayOutcome {
    /// Asked for; no emulator process seen yet.
    Starting,
    /// The emulator process is running (or EmuWiz closed before it ended
    /// and has not looked since).
    Running,
    /// EmuWiz saw it end normally.
    Exited,
    /// EmuWiz saw it end with an error, a signal or a crash record.
    ExitedAbnormally,
    /// No emulator process was ever started.
    FailedToStart,
    /// The process is gone and EmuWiz did not see how it ended.
    EndNotSeen,
}

/// One launch, for a list. Built from a session record; no file paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlayEntry {
    pub session_id: String,
    /// The Library game, when the launch came from one.
    pub library_id: Option<i64>,
    pub title: String,
    /// Emulator or route; empty when it was not known.
    pub emulator: String,
    pub core: Option<String>,
    pub requested_unix: i64,
    pub started_unix: Option<i64>,
    pub ended_unix: Option<i64>,
    pub duration_seconds: Option<i64>,
    pub outcome: PlayOutcome,
    /// The journal's own one-line wording of the outcome.
    pub outcome_words: String,
}

impl PlayEntry {
    pub fn from_record(record: &SessionRecord) -> Self {
        let outcome = match record.state {
            SessionState::Requested => PlayOutcome::Starting,
            SessionState::Started => PlayOutcome::Running,
            SessionState::NeverStarted => PlayOutcome::FailedToStart,
            SessionState::EndNotSeen => PlayOutcome::EndNotSeen,
            SessionState::Ended => {
                if record.end.as_ref().is_some_and(|end| end.abnormal()) {
                    PlayOutcome::ExitedAbnormally
                } else {
                    PlayOutcome::Exited
                }
            }
        };
        Self {
            session_id: record.session_id.clone(),
            library_id: record.game.library_id,
            title: record.game.title.clone(),
            emulator: record.launch.emulator.clone(),
            core: record.launch.core.clone(),
            requested_unix: record.requested_unix,
            started_unix: record.started_unix,
            ended_unix: record.ended_unix,
            duration_seconds: record.duration_seconds(),
            outcome,
            outcome_words: record.status_line(),
        }
    }
}

/// What is stored, for a confirmation ("N entries will be removed").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct HistorySummary {
    /// Entries [`PlayHistory::clear`] would remove now.
    pub clearable: usize,
    /// Sessions still open (a game running now); kept by clearing.
    pub open: usize,
    /// Record files that cannot be read as a record. Not shown; clearing
    /// removes them too.
    pub unreadable: usize,
}

/// What [`PlayHistory::clear`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ClearOutcome {
    pub removed: usize,
    /// Open sessions, kept.
    pub kept_open: usize,
    /// Records that could not be removed (each was left as it was).
    pub failed: usize,
}

/// Whether play history is being recorded under the save-continuity folder
/// `root`. On unless switched off. If the switch cannot be examined, the
/// answer is "off": nothing is recorded against a choice that cannot be read.
pub fn recording_enabled(root: &Path) -> bool {
    match std::fs::symlink_metadata(root.join(RECORDING_OFF_MARKER)) {
        Ok(_) => false,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// A record's exact file name: `<12 digits>-<9 digits>-<16 hex>.json`.
fn is_record_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    let parts: Vec<&str> = stem.split('-').collect();
    matches!(parts.as_slice(), [seconds, order, id]
        if seconds.len() == 12 && seconds.bytes().all(|b| b.is_ascii_digit())
            && order.len() == 9 && order.bytes().all(|b| b.is_ascii_digit())
            && id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The record name inside a staged name, if it is one.
fn staged_original(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(STAGED_PREFIX)?;
    // `<pid>-<counter>-<record name>`
    let mut parts = rest.splitn(3, '-');
    let (pid, counter, original) = (parts.next()?, parts.next()?, parts.next()?);
    (pid.bytes().all(|b| b.is_ascii_digit())
        && counter.bytes().all(|b| b.is_ascii_digit())
        && is_record_name(original))
    .then_some(original)
}

/// What a record file's content says about removing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Content {
    /// A session not over yet: never removed.
    Open,
    /// A finished session.
    Finished,
    /// Not readable as a record.
    Unreadable,
}

fn judge(bytes: &[u8]) -> Content {
    // Judged on the state field alone, so a record written by a newer
    // EmuWiz with more fields is still recognised as open. Only the states
    // this build knows to be final count as finished: a state added by a
    // newer build is treated as still open and never removed.
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Content::Unreadable;
    };
    match value.get("state").and_then(serde_json::Value::as_str) {
        Some("ended" | "never_started" | "end_not_seen") => Content::Finished,
        Some(_) => Content::Open,
        None => Content::Unreadable,
    }
}

/// Reads a regular file by name, with its identity.
fn read_entry(directory: &DirectoryHandle, name: &OsStr) -> std::io::Result<(Content, (u64, u64))> {
    let file = directory.open_file(name)?;
    let metadata = file.metadata()?;
    let identity = (metadata.dev(), metadata.ino());
    if metadata.len() > MAX_RECORD_BYTES {
        return Ok((Content::Unreadable, identity));
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
    Ok((judge(&bytes), identity))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    Removed,
    KeptOpen,
    /// Not a regular file, or gone already: nothing was done.
    Skipped,
}

/// Removes one record, by the safe route: examine it, rename it (never
/// replacing anything) to a staging name, and remove the staged file only
/// if it is still the file that was examined.
fn remove_record(directory: &DirectoryHandle, name: &str) -> std::io::Result<Removal> {
    let os_name = OsStr::new(name);
    match directory.lstat(os_name)? {
        Some(EntryKind::RegularFile { .. }) => {}
        _ => return Ok(Removal::Skipped),
    }
    let (content, identity) = match read_entry(directory, os_name) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Removal::Skipped),
        Err(error) => return Err(error),
    };
    if content == Content::Open {
        return Ok(Removal::KeptOpen);
    }
    let staged = format!(
        "{STAGED_PREFIX}{}-{}-{name}",
        std::process::id(),
        STAGE_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let os_staged = OsStr::new(&staged);
    match directory.rename_no_replace(os_name, os_staged) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Removal::Skipped),
        Err(error) => return Err(error),
    }
    let (now, staged_identity) = match read_entry(directory, os_staged) {
        Ok(read) => read,
        // Another clear or trim settled the staged copy first (removed it,
        // or put an open record back): nothing is lost and nothing failed.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Removal::Skipped),
        Err(error) => return Err(error),
    };
    if staged_identity == identity || now != Content::Open {
        // The file examined, or a later version of a record that was
        // already finished (a finished session never reopens).
        directory.unlink(os_staged)?;
        return Ok(Removal::Removed);
    }
    // Rewritten as open in between: put it back. If a newer version has
    // taken the name since, that one is current and this copy is stale.
    match directory.rename_no_replace(os_staged, os_name) {
        Ok(()) => Ok(Removal::KeptOpen),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            directory.unlink(os_staged)?;
            Ok(Removal::KeptOpen)
        }
        Err(error) => Err(error),
    }
}

/// Settles a staged file an interrupted removal left behind: an open
/// session goes back under its own name; anything else is removed.
fn settle_staged(directory: &DirectoryHandle, staged: &str, original: &str) {
    let os_staged = OsStr::new(staged);
    if !matches!(
        directory.lstat(os_staged),
        Ok(Some(EntryKind::RegularFile { .. }))
    ) {
        return;
    }
    match read_entry(directory, os_staged) {
        Ok((Content::Open, _)) => {
            match directory.rename_no_replace(os_staged, OsStr::new(original)) {
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let _ = directory.unlink(os_staged);
                }
                _ => {}
            }
        }
        Ok(_) => {
            let _ = directory.unlink(os_staged);
        }
        Err(_) => {}
    }
}

pub struct PlayHistory {
    root: PathBuf,
    limits: PlayHistoryLimits,
}

impl PlayHistory {
    /// Play history in the person's own save-continuity folder.
    pub fn open_default() -> Result<Self, ContinuityError> {
        let root = super::default_root().map_err(|error| ContinuityError::Io(error.to_string()))?;
        Ok(Self::at(root))
    }

    /// Play history under the save-continuity folder `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            limits: PlayHistoryLimits::default(),
        }
    }

    pub fn with_limits(mut self, limits: PlayHistoryLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn limits(&self) -> PlayHistoryLimits {
        self.limits
    }

    pub fn is_enabled(&self) -> bool {
        recording_enabled(&self.root)
    }

    /// Switches recording on or off. Off keeps what is stored; on removes
    /// only the switch file (and refuses one that is not a regular file).
    pub fn set_enabled(&self, enabled: bool) -> Result<(), ContinuityError> {
        let marker = self.root.join(RECORDING_OFF_MARKER);
        if enabled {
            return match std::fs::symlink_metadata(&marker) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(io("cannot examine", &marker, error)),
                Ok(metadata) if metadata.file_type().is_file() => {
                    std::fs::remove_file(&marker)
                        .map_err(|error| io("cannot remove", &marker, error))?;
                    sync_folder(&self.root);
                    Ok(())
                }
                Ok(_) => Err(ContinuityError::Refused(format!(
                    "{} is not a regular file; it was left as it is",
                    marker.display()
                ))),
            };
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)
            .map_err(|error| io("cannot create", &self.root, error))?;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&marker)
        {
            Ok(file) => {
                let _ = file.sync_all();
                sync_folder(&self.root);
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(io("cannot create", &marker, error)),
        }
    }

    /// The newest `limit` launches, newest first. Reads only; never creates
    /// a folder. Damaged files are skipped.
    pub fn recent(&self, limit: usize) -> Vec<PlayEntry> {
        read_recorded_sessions(&self.root, limit)
            .iter()
            .map(PlayEntry::from_record)
            .collect()
    }

    /// The most recent launch of each Library game that got as far as
    /// starting an emulator, newest first, at most `limit` games. For
    /// "recently played". Launches with no Library game are left out.
    pub fn recently_played(&self, limit: usize) -> Vec<PlayEntry> {
        let mut seen = HashSet::new();
        read_recorded_sessions(&self.root, self.limits.max_records)
            .iter()
            .map(PlayEntry::from_record)
            .filter(|entry| {
                !matches!(
                    entry.outcome,
                    PlayOutcome::FailedToStart | PlayOutcome::Starting
                )
            })
            .filter(|entry| entry.library_id.is_some_and(|id| seen.insert(id)))
            .take(limit)
            .collect()
    }

    /// The `sessions/` folder, opened and checked to be a real directory.
    /// `None` when there is none yet (nothing recorded).
    fn sessions(&self) -> Result<Option<DirectoryHandle>, ContinuityError> {
        let path = self.root.join(SESSIONS);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io("cannot examine", &path, error)),
        };
        if !metadata.file_type().is_dir() {
            return Err(ContinuityError::Refused(format!(
                "{} is not a folder; nothing was changed",
                path.display()
            )));
        }
        DirectoryHandle::open_verified(&path, DirectoryIdentity::of_metadata(&metadata))
            .map(Some)
            .map_err(|error| io("cannot open", &path, error))
    }

    /// Names in `sessions/`, sorted (oldest record first).
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join(SESSIONS))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        names
    }

    /// Drops the journal's "not over" mark for a record that was removed.
    /// Only an empty regular file of the record's own name is removed.
    fn unlist(&self, name: &str) {
        let folder = self.root.join(OPEN_LIST);
        // Never through a linked folder.
        if !std::fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.file_type().is_dir()) {
            return;
        }
        let listed = folder.join(name);
        if std::fs::symlink_metadata(&listed)
            .is_ok_and(|metadata| metadata.file_type().is_file() && metadata.len() == 0)
        {
            let _ = std::fs::remove_file(&listed);
        }
    }

    /// Counts what is stored. Reads only.
    pub fn summary(&self) -> HistorySummary {
        let mut summary = HistorySummary::default();
        let Ok(Some(directory)) = self.sessions() else {
            return summary;
        };
        for name in self.names().iter().filter(|name| is_record_name(name)) {
            if !matches!(
                directory.lstat(OsStr::new(name)),
                Ok(Some(EntryKind::RegularFile { .. }))
            ) {
                continue;
            }
            match read_entry(&directory, OsStr::new(name)) {
                Ok((Content::Open, _)) => summary.open += 1,
                Ok((Content::Finished, _)) => summary.clearable += 1,
                Ok((Content::Unreadable, _)) => {
                    summary.clearable += 1;
                    summary.unreadable += 1;
                }
                Err(_) => {}
            }
        }
        summary
    }

    /// Removes every finished record. Open sessions and the switch stay.
    pub fn clear(&self) -> Result<ClearOutcome, ContinuityError> {
        let mut outcome = ClearOutcome::default();
        let Some(directory) = self.sessions()? else {
            return Ok(outcome);
        };
        self.settle_staged_in(&directory);
        for name in self.names().iter().filter(|name| is_record_name(name)) {
            match remove_record(&directory, name) {
                Ok(Removal::Removed) => {
                    outcome.removed += 1;
                    self.unlist(name);
                }
                Ok(Removal::KeptOpen) => outcome.kept_open += 1,
                Ok(Removal::Skipped) => {}
                Err(error) => {
                    log::warn!("play history: a record could not be removed: {error}");
                    outcome.failed += 1;
                }
            }
        }
        let _ = directory.sync();
        Ok(outcome)
    }

    /// Brings the store back within its limits, oldest finished records
    /// first. Returns how many were removed. Open sessions are never
    /// removed, even if that leaves the store over its limits.
    pub fn trim(&self) -> Result<usize, ContinuityError> {
        let Some(directory) = self.sessions()? else {
            return Ok(0);
        };
        self.settle_staged_in(&directory);
        let mut records: Vec<(String, u64)> = self
            .names()
            .into_iter()
            .filter(|name| is_record_name(name))
            .filter_map(|name| match directory.lstat(OsStr::new(&name)) {
                Ok(Some(EntryKind::RegularFile { len })) => Some((name, len)),
                _ => None,
            })
            .collect();
        let mut count = records.len();
        let mut bytes: u64 = records.iter().map(|(_, len)| *len).sum();
        if count <= self.limits.max_records && bytes <= self.limits.max_bytes {
            return Ok(0);
        }
        let mut removed = 0;
        for (name, len) in records.drain(..) {
            if count <= self.limits.max_records && bytes <= self.limits.max_bytes {
                break;
            }
            match remove_record(&directory, &name) {
                Ok(Removal::Removed) => {
                    self.unlist(&name);
                    removed += 1;
                    count -= 1;
                    bytes = bytes.saturating_sub(len);
                }
                Ok(Removal::Skipped) => {
                    count -= 1;
                    bytes = bytes.saturating_sub(len);
                }
                Ok(Removal::KeptOpen) => {}
                Err(error) => {
                    log::warn!("play history: an old record could not be removed: {error}");
                }
            }
        }
        if removed > 0 {
            let _ = directory.sync();
        }
        Ok(removed)
    }

    fn settle_staged_in(&self, directory: &DirectoryHandle) {
        for name in self.names() {
            if let Some(original) = staged_original(&name) {
                settle_staged(directory, &name, original);
            }
        }
    }
}

fn sync_folder(folder: &Path) {
    if let Ok(handle) = std::fs::File::open(folder) {
        let _ = handle.sync_all();
    }
}

#[cfg(test)]
#[path = "tests/play_history.rs"]
mod tests;
