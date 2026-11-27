//! Leftover session folders (owner follow-up F-scratch-sweep).
//!
//! **Tier A, for the reviewer.** A session folder stays behind when the
//! finder ends without its close step (a crash, a power cut, a kill). This
//! module lists such folders and removes one, only when the user names it.
//!
//! [`list_leftovers`] is read-only. A folder is offered for removal only
//! when every check holds:
//! - its name is `session-<16 hex>` in the scratch parent (which passes the
//!   same checks as at creation: real path, ours, not writable by others);
//! - it is a real directory (not a link), owned by this user;
//! - its marker is a regular file (not a link) holding a 32-hex token;
//! - no running session holds its lock (see [`super::scratch_cleanup`]);
//! - no process of this user has it as working folder or root, has a file
//!   open or mapped in it, or names it in its environment (a session started
//!   by an older build holds no lock; a RetroArch left running after the
//!   finder was killed has its HOME there); /proc unreadable keeps it;
//! - nothing in it was modified in the last [`LEFTOVER_MIN_AGE`];
//! - nothing is mounted inside and every folder is on its device.
//!
//! [`remove_leftover`] needs the folder's name *and* the token the listing
//! showed, so only the folder the user saw is removed. It repeats every
//! check, keeps the lock for the whole removal, and then deletes through
//! [`ScratchFolder::discard`], which checks identity, marker and mounts
//! once more. Any failed check keeps everything and says why.

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::scratch_cleanup::{
    Counts, Discard, MARKER, SESSION_PREFIX, ScratchFolder, check_parent, open_dir, survey_tree,
    try_lock,
};

/// A folder changed more recently than this is never offered.
pub const LEFTOVER_MIN_AGE: Duration = Duration::from_secs(10 * 60);
/// Most `session-*` entries of the scratch parent looked at.
const PARENT_ENTRY_LIMIT: usize = 4096;

/// A leftover session folder that may be removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub name: String,
    pub folder: PathBuf,
    /// The marker's token: [`remove_leftover`] needs it back.
    pub token: String,
    pub counts: Counts,
    /// Since the newest change inside.
    pub age: Duration,
}

/// A session folder that is kept, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub name: String,
    pub reason: String,
}

/// What [`list_leftovers`] found. Nothing is changed by finding it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub leftovers: Vec<Leftover>,
    pub kept: Vec<Kept>,
}

fn is_session_name(name: &str) -> bool {
    name.strip_prefix(SESSION_PREFIX).is_some_and(|hex| {
        hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn is_token(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Lists the session folders under `parent`. A missing parent lists
/// nothing.
pub fn list_leftovers(parent: &Path) -> Result<Listing, String> {
    let mut listing = Listing::default();
    match fs::symlink_metadata(parent) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(listing),
        _ => check_parent(parent)?,
    }
    let mut names: Vec<String> = Vec::new();
    for entry in fs::read_dir(parent).map_err(|e| format!("{}: {e}", parent.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", parent.display()))?;
        if names.len() >= PARENT_ENTRY_LIMIT {
            return Err(format!(
                "{} holds more than {PARENT_ENTRY_LIMIT} session folders",
                parent.display()
            ));
        }
        if let Some(name) = entry.file_name().to_str()
            && name.starts_with(SESSION_PREFIX)
        {
            names.push(name.to_string());
        }
    }
    names.sort();
    for name in names {
        match examine(parent, &name) {
            // The lock is released when `held` is dropped here.
            Ok((leftover, _held)) => listing.leftovers.push(leftover),
            Err(reason) => listing.kept.push(Kept { name, reason }),
        }
    }
    Ok(listing)
}

/// Removes the leftover `name` under `parent` if it still passes every
/// check and still holds `token` (as listed). `Err`: nothing was removed.
pub fn remove_leftover(parent: &Path, name: &str, token: &str) -> Result<Discard, String> {
    check_parent(parent)?;
    if !is_token(token) {
        return Err("the token must be the 32 hex characters the listing showed".into());
    }
    let (leftover, held) = examine(parent, name)?;
    if leftover.token != token {
        return Err(format!(
            "{name} no longer holds the listed token; list the leftovers again"
        ));
    }
    let meta = held.metadata().map_err(|e| format!("{name}: {e}"))?;
    log::info!(
        "cheat finder: removing leftover session folder {} on request ({} files, {} bytes)",
        leftover.folder.display(),
        leftover.counts.files,
        leftover.counts.bytes
    );
    // `held` keeps the lock until the folder is gone or kept.
    Ok(ScratchFolder::adopt(
        leftover.folder,
        held,
        leftover.token,
        meta.dev(),
        meta.ino(),
    )
    .discard())
}

/// Every check of the module doc. On success returns the folder's open,
/// locked descriptor: the lock lasts as long as it.
fn examine(parent: &Path, name: &str) -> Result<(Leftover, File), String> {
    if !is_session_name(name) {
        return Err("not a session folder name".into());
    }
    let folder = parent.join(name);
    let before = fs::symlink_metadata(&folder).map_err(|e| e.to_string())?;
    if !before.file_type().is_dir() {
        return Err("not a real folder (a link or a file)".into());
    }
    // SAFETY: geteuid has no preconditions.
    if before.uid() != unsafe { libc::geteuid() } {
        return Err("not owned by this user".into());
    }
    let held = open_dir(&folder)?;
    let meta = held.metadata().map_err(|e| e.to_string())?;
    if meta.dev() != before.dev() || meta.ino() != before.ino() {
        return Err("the folder changed while it was checked".into());
    }
    // Up to three tries 100 ms apart: a process forked at this moment holds
    // a copy of a lock-holding descriptor until it execs. A running session
    // holds its lock for its whole life and is refused every time.
    let mut locked = try_lock(&held)?;
    for _ in 0..2 {
        if locked {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        locked = try_lock(&held)?;
    }
    if !locked {
        return Err("in use: a running Cheat Finder session holds it".into());
    }
    let token = read_marker(&folder)?;
    if let Some(pid) = still_used_by(&folder)? {
        return Err(format!("in use: process {pid} uses a file or folder in it"));
    }
    let (counts, newest) = survey_tree(&folder, meta.dev())?;
    let newest = newest.max(meta.mtime());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs() as i64;
    let age = Duration::from_secs(now.saturating_sub(newest).max(0) as u64);
    if age < LEFTOVER_MIN_AGE {
        return Err(format!(
            "changed {} s ago; it may still be in use (try again later)",
            age.as_secs()
        ));
    }
    Ok((
        Leftover {
            name: name.to_string(),
            folder,
            token,
            counts,
            age,
        },
        held,
    ))
}

/// The marker's token: a regular file (not a link) of 32 hex and a newline.
fn read_marker(folder: &Path) -> Result<String, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(folder.join(MARKER))
        .map_err(|e| format!("no Cheat Finder marker: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("marker: {e}"))?;
    if !meta.file_type().is_file() || meta.len() > 64 {
        return Err("the marker is not a Cheat Finder marker".into());
    }
    let mut text = String::new();
    file.take(64)
        .read_to_string(&mut text)
        .map_err(|e| format!("marker: {e}"))?;
    let token = text.strip_suffix('\n').unwrap_or(&text);
    if !is_token(token) {
        return Err("the marker is not a Cheat Finder marker".into());
    }
    Ok(token.to_string())
}

/// A process of this user that may use `folder`: its working folder, root,
/// executable, an open file or a mapped file is inside it, or its
/// environment names a path inside it (a session's RetroArch has its HOME
/// and config there, even with nothing open, e.g. after the finder itself
/// was killed). Read from /proc; `Err` when /proc cannot be listed, so the
/// folder is kept. Other users' processes cannot be read and are not ours
/// to judge. This process is left out: it holds the folder open to lock it,
/// and a session of its own would hold the lock.
///
/// Known limit: a process that runs in another mount namespace (a sandbox)
/// sees its own paths; it is still found by its environment when the
/// finder set the paths, as in every finder session.
fn used_by(folder: &Path) -> Result<Option<u32>, String> {
    use std::os::unix::ffi::OsStrExt;
    let inside = |p: &Path| p.starts_with(folder);
    let needle = folder.as_os_str().as_bytes();
    let me = std::process::id();
    let procs = fs::read_dir("/proc")
        .map_err(|e| format!("cannot check running processes (/proc: {e}), so it is kept"))?;
    for entry in procs.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me {
            continue;
        }
        let base = entry.path();
        for link in ["cwd", "root", "exe"] {
            if fs::read_link(base.join(link)).is_ok_and(|p| inside(&p)) {
                return Ok(Some(pid));
            }
        }
        if let Ok(fds) = fs::read_dir(base.join("fd")) {
            for fd in fds.flatten() {
                if fs::read_link(fd.path()).is_ok_and(|p| inside(&p)) {
                    return Ok(Some(pid));
                }
            }
        }
        // Mapped files and the environment: any mention of the folder's path
        // (a prefix match is enough to keep it; it can only over-keep).
        for file in ["maps", "environ"] {
            if let Ok(bytes) = read_bounded(&base.join(file), 4 << 20)
                && bytes.windows(needle.len()).any(|w| w == needle)
            {
                return Ok(Some(pid));
            }
        }
    }
    Ok(None)
}

/// [`used_by`], looked at up to three times 100 ms apart: a process must
/// still use the folder at the last look. A process just forked by this one
/// briefly holds copies of our own open descriptors (the folder lock, a
/// marker being read) until it execs; it is not a user of the folder. A
/// real user (RetroArch, a shell in it) is seen every time. `Err` (cannot
/// look) keeps the folder.
fn still_used_by(folder: &Path) -> Result<Option<u32>, String> {
    let mut seen = None;
    for look in 0..3 {
        if look > 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        seen = used_by(folder)?;
        if seen.is_none() {
            return Ok(None);
        }
    }
    Ok(seen)
}

fn read_bounded(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;
