//! The finder session's own scratch folder: created, then really discarded.
//!
//! **Tier A, for the reviewer.** This is the only code in the Cheat Finder
//! that deletes a directory tree. It deletes only a folder it created
//! itself in this process, and only when every check below still holds.
//!
//! Layout: `<parent>/session-<16 hex>/` (mode 0700), holding
//! - `.emuwiz-finder-scratch`: a marker file (mode 0600) with a random
//!   32-hex token, written with `create_new` right after the folder;
//! - `scratch/`: the empty folder handed to the session as its scratch root.
//!
//! [`ScratchFolder::discard`] deletes the session folder only if:
//! 1. the path still names the folder we created: same device and inode as
//!    the descriptor we hold open from creation (so the inode cannot be
//!    reused by a replacement);
//! 2. the marker is still a regular file (not a link) holding our token;
//! 3. a walk of the tree, which never follows links, finds every directory
//!    on the folder's own device and none of them a mount point (the
//!    `statx` mount-root flag, which also catches a bind mount from the
//!    same disk); a kernel that cannot report the flag refuses.
//!
//! Any failed check keeps everything and says why. The delete itself is
//! `std::fs::remove_dir_all`, which on Linux removes links as links and
//! never follows them out of the tree. A delete that fails part way is
//! [`Discard::PartlyRemoved`], logged as an error with what is left.
//! Remaining window (follow-up F-swap-window, not closed): a process
//! running as the same user could swap the folder's path between the last
//! check and the delete, inside folders that are 0700 and ours.
//! Every removal, and every refusal, is logged.
//!
//! A folder that is never discarded (no `discard` call, a refusal, or a
//! crash) is kept, never deleted on drop.
//!
//! While a session runs, its process holds an exclusive `flock` on the
//! session folder (on the descriptor held from creation). The leftovers
//! sweep ([`super::leftovers`]) never touches a locked folder.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Name of the marker file in the session folder.
pub const MARKER: &str = ".emuwiz-finder-scratch";
/// Prefix of each session folder under the parent.
pub const SESSION_PREFIX: &str = "session-";
/// Largest marker file read back (the token is 32 hex plus a newline).
const MARKER_MAX: u64 = 64;

/// True when `path` (not followed if a link) is the root of a mount.
/// Refuses when the kernel cannot say.
pub fn is_mount_root(path: &Path) -> Result<bool, String> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("{}: path holds a NUL byte", path.display()))?;
    let mut stx = std::mem::MaybeUninit::<libc::statx>::zeroed();
    // SAFETY: `c` is a valid NUL-terminated path and `stx` points to a
    // writable statx buffer that lives across the call.
    let rc = unsafe {
        libc::statx(
            libc::AT_FDCWD,
            c.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_SYNC_AS_STAT,
            libc::STATX_TYPE,
            stx.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(format!(
            "{}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: statx succeeded, so it filled the buffer (which was zeroed).
    let stx = unsafe { stx.assume_init() };
    let flag = libc::STATX_ATTR_MOUNT_ROOT as u64;
    if stx.stx_attributes_mask & flag == 0 {
        return Err(format!(
            "{}: this system cannot report mount points, so nothing is deleted",
            path.display()
        ));
    }
    Ok(stx.stx_attributes & flag != 0)
}

/// What [`ScratchFolder::discard`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discard {
    /// The folder is gone (checked after the delete). The counts are of the
    /// tree as surveyed right before the delete; `dirs` includes the
    /// session folder itself.
    Removed {
        files: u64,
        dirs: u64,
        links: u64,
        bytes: u64,
    },
    /// A check failed: nothing was removed.
    Kept { folder: PathBuf, reason: String },
    /// The delete started and stopped part way: some of the tree, perhaps
    /// the marker, may already be gone. `remaining` is what was counted
    /// after the failure (`None` if the rest could not be counted).
    PartlyRemoved {
        folder: PathBuf,
        reason: String,
        remaining: Option<Counts>,
    },
}

/// Files, folders, links and file bytes in a tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub files: u64,
    pub dirs: u64,
    pub links: u64,
    pub bytes: u64,
}

/// Takes the session lock without waiting. `Ok(false)`: another process
/// (a running session) holds it.
pub(crate) fn try_lock(dir: &File) -> Result<bool, String> {
    // SAFETY: flock on a descriptor we own; no memory is involved.
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(false)
    } else {
        Err(format!("session lock: {e}"))
    }
}

/// Opens a folder without following a link, as a directory.
pub(crate) fn open_dir(dir: &Path) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))
}

/// A session folder this process created.
#[derive(Debug)]
pub struct ScratchFolder {
    dir: PathBuf,
    token: String,
    dev: u64,
    ino: u64,
    /// Held open so the inode cannot be freed and reused while we run.
    _held: File,
}

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    // SAFETY: getrandom writes at most `buf.len()` bytes into our buffer.
    let n = unsafe { libc::getrandom(buf.as_mut_ptr().cast(), buf.len(), 0) };
    if n < 0 {
        return Err(format!("getrandom: {}", std::io::Error::last_os_error()));
    }
    if n as usize != buf.len() {
        return Err(format!("getrandom gave {n} of {} bytes", buf.len()));
    }
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// The parent must be absolute, its own real path (no links anywhere in
/// it), a real directory, ours, and not writable by group or others.
pub(crate) fn check_parent(parent: &Path) -> Result<(), String> {
    if !parent.is_absolute() {
        return Err(format!("{} is not an absolute path", parent.display()));
    }
    match fs::canonicalize(parent) {
        Ok(real) if real == parent => {}
        Ok(real) => {
            return Err(format!(
                "{} is not its real path ({}); give the real path, with no links in it",
                parent.display(),
                real.display()
            ));
        }
        Err(e) => return Err(format!("{}: {e}", parent.display())),
    }
    let meta = fs::symlink_metadata(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    if !meta.file_type().is_dir() {
        return Err(format!("{} is not a real directory", parent.display()));
    }
    // SAFETY: geteuid has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } {
        return Err(format!("{} is not owned by this user", parent.display()));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} can be written by group or others (mode {:o})",
            parent.display(),
            meta.mode() & 0o777
        ));
    }
    Ok(())
}

impl ScratchFolder {
    /// Creates `parent/session-<16 hex>/` with its marker and an empty
    /// `scratch/`. `parent` must already exist (see [`check_parent`]).
    pub fn create(parent: &Path) -> Result<Self, String> {
        check_parent(parent)?;
        for _ in 0..16 {
            let dir = parent.join(format!("{SESSION_PREFIX}{}", random_hex(8)?));
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Self::finish(dir),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", dir.display())),
            }
        }
        Err("could not pick an unused session folder name".into())
    }

    fn finish(dir: PathBuf) -> Result<Self, String> {
        let held = open_dir(&dir)?;
        match try_lock(&held) {
            Ok(true) => {}
            Ok(false) => return Err(format!("{}: locked by another process", dir.display())),
            // Some filesystems (NFS without local_lock) cannot lock a
            // folder: the session runs unlocked; the leftovers sweep then
            // relies on its other checks (it treats a lock error as "keep").
            Err(e) => log::warn!(
                "cheat finder: {}: {e}; continuing without the session lock",
                dir.display()
            ),
        }
        let meta = held
            .metadata()
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let token = random_hex(16)?;
        let marker = dir.join(MARKER);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&marker)
            .and_then(|mut f| writeln!(f, "{token}"))
            .map_err(|e| format!("{}: {e}", marker.display()))?;
        let scratch = dir.join("scratch");
        DirBuilder::new()
            .mode(0o700)
            .create(&scratch)
            .map_err(|e| format!("{}: {e}", scratch.display()))?;
        log::info!("cheat finder: scratch folder created: {}", dir.display());
        Ok(Self {
            dir,
            token,
            dev: meta.dev(),
            ino: meta.ino(),
            _held: held,
        })
    }

    /// A leftover session folder taken over for [`Self::discard`]: `held`
    /// is its open descriptor, already locked by the caller, and `dev`,
    /// `ino` and `token` are what the caller checked. `discard` checks
    /// them all again before deleting anything.
    pub(crate) fn adopt(dir: PathBuf, held: File, token: String, dev: u64, ino: u64) -> Self {
        debug_assert!(
            held.metadata()
                .is_ok_and(|m| m.dev() == dev && m.ino() == ino)
        );
        Self {
            dir,
            token,
            dev,
            ino,
            _held: held,
        }
    }

    /// The session folder (holds the marker and `scratch/`).
    pub fn folder(&self) -> &Path {
        &self.dir
    }

    /// The empty folder to pass to the session as its scratch root.
    pub fn scratch(&self) -> PathBuf {
        self.dir.join("scratch")
    }

    fn still_ours(&self) -> Result<(), String> {
        match fs::symlink_metadata(&self.dir) {
            Ok(m) if m.file_type().is_dir() && m.dev() == self.dev && m.ino() == self.ino => {}
            Ok(_) => return Err("the folder at this path is not the one the finder created".into()),
            Err(e) => return Err(format!("cannot check the folder: {e}")),
        }
        // Opened without following a link and without blocking (a FIFO in
        // its place cannot hang us), then checked on the opened file.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(self.dir.join(MARKER))
            .map_err(|e| format!("marker: {e}"))?;
        let meta = file.metadata().map_err(|e| format!("marker: {e}"))?;
        if !meta.file_type().is_file() || meta.len() > MARKER_MAX {
            return Err("the marker is not the file the finder wrote".into());
        }
        let mut text = String::new();
        file.take(MARKER_MAX)
            .read_to_string(&mut text)
            .map_err(|e| format!("marker: {e}"))?;
        if text.trim_end_matches('\n') != self.token {
            return Err("the marker does not hold this session's token".into());
        }
        Ok(())
    }

    /// Counts the tree without following links; refuses a directory on
    /// another device or one that is a mount point (the folder included).
    fn survey(&self) -> Result<Counts, String> {
        survey_tree(&self.dir, self.dev).map(|(counts, _)| counts)
    }
}

/// Counts the tree at `root` without following links, and the newest
/// modification time (seconds) of anything in it; refuses a directory not on
/// `dev` or one that is a mount point (`root` included).
pub(crate) fn survey_tree(root: &Path, dev: u64) -> Result<(Counts, i64), String> {
    let (mut files, mut dirs, mut links, mut bytes) = (0, 0, 0, 0);
    let mut newest = i64::MIN;
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if is_mount_root(&dir)? {
            return Err(format!("{} is a mount point", dir.display()));
        }
        dirs += 1;
        let entries = fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let path = entry.path();
            let meta =
                fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            newest = newest.max(meta.mtime());
            let kind = meta.file_type();
            if kind.is_symlink() {
                links += 1;
            } else if kind.is_dir() {
                if meta.dev() != dev {
                    return Err(format!(
                        "{} is on another device (something is mounted inside)",
                        path.display()
                    ));
                }
                pending.push(path);
            } else {
                files += 1;
                bytes += meta.len();
            }
        }
    }
    Ok((
        Counts {
            files,
            dirs,
            links,
            bytes,
        },
        newest,
    ))
}

impl ScratchFolder {
    /// Deletes the session folder if every check passes; otherwise keeps
    /// all of it. Consumes the folder either way.
    pub fn discard(self) -> Discard {
        let kept = |reason: String| {
            log::warn!(
                "cheat finder: scratch folder kept: {} ({reason})",
                self.dir.display()
            );
            Discard::Kept {
                folder: self.dir.clone(),
                reason,
            }
        };
        if let Err(reason) = self.still_ours() {
            return kept(reason);
        }
        let counts = match self.survey() {
            Ok(counts) => counts,
            Err(reason) => return kept(reason),
        };
        // Re-check right before deleting.
        if let Err(reason) = self.still_ours() {
            return kept(reason);
        }
        let result = fs::remove_dir_all(&self.dir);
        let gone = matches!(
            fs::symlink_metadata(&self.dir),
            Err(e) if e.kind() == ErrorKind::NotFound
        );
        match result {
            Ok(()) if gone => {
                let Counts {
                    files,
                    dirs,
                    links,
                    bytes,
                } = counts;
                log::info!(
                    "cheat finder: scratch folder removed: {} (now gone; it held {files} files, \
                     {dirs} folders, {links} links, {bytes} bytes)",
                    self.dir.display()
                );
                Discard::Removed {
                    files,
                    dirs,
                    links,
                    bytes,
                }
            }
            other => {
                let reason = match other {
                    Err(e) => format!("removal stopped part way: {e}"),
                    Ok(()) => "the folder is still there after the delete".into(),
                };
                // What is left, counted the same way (never following links).
                let remaining = self.survey().ok();
                log::error!(
                    "cheat finder: scratch folder partly removed: {} ({reason}); left: {remaining:?}",
                    self.dir.display()
                );
                Discard::PartlyRemoved {
                    folder: self.dir.clone(),
                    reason,
                    remaining,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn parent() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    /// The parent's real path (the temp folder's own path may hold links).
    fn real(p: &tempfile::TempDir) -> PathBuf {
        fs::canonicalize(p.path()).unwrap()
    }

    #[test]
    fn creates_marker_and_empty_scratch() {
        let p = parent();
        let s = ScratchFolder::create(&real(&p)).unwrap();
        let name = s.folder().file_name().unwrap().to_str().unwrap().to_owned();
        assert!(name.starts_with(SESSION_PREFIX) && name.len() == SESSION_PREFIX.len() + 16);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(s.folder()), 0o700);
        assert_eq!(mode(&s.folder().join(MARKER)), 0o600);
        assert_eq!(fs::read_dir(s.scratch()).unwrap().count(), 0);
        let marker = fs::read_to_string(s.folder().join(MARKER)).unwrap();
        assert_eq!(marker.trim().len(), 32);
    }

    #[test]
    fn discards_its_own_tree_including_links_but_nothing_they_point_to() {
        let p = parent();
        let outside = p.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"keep").unwrap();
        let s = ScratchFolder::create(&real(&p)).unwrap();
        let scratch = s.scratch();
        fs::create_dir_all(scratch.join("saves/deep")).unwrap();
        fs::write(scratch.join("saves/deep/a.srm"), b"12345").unwrap();
        std::os::unix::fs::symlink(&outside, scratch.join("link-to-outside")).unwrap();
        std::os::unix::fs::symlink(outside.join("keep.txt"), scratch.join("file-link")).unwrap();
        let folder = s.folder().to_path_buf();
        match s.discard() {
            Discard::Removed { files, links, .. } => {
                assert_eq!(files, 2, "marker and a.srm");
                assert_eq!(links, 2);
            }
            other => panic!("{other:?}"),
        }
        assert!(!folder.exists());
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
    }

    #[test]
    fn keeps_everything_when_the_marker_changed() {
        let p = parent();
        let s = ScratchFolder::create(&real(&p)).unwrap();
        fs::write(s.folder().join(MARKER), b"0000\n").unwrap();
        let folder = s.folder().to_path_buf();
        assert!(matches!(s.discard(), Discard::Kept { reason, .. } if reason.contains("token")));
        assert!(folder.join("scratch").exists());
    }

    #[test]
    fn keeps_everything_when_the_marker_is_missing_or_a_link() {
        let p = parent();
        let s = ScratchFolder::create(&real(&p)).unwrap();
        fs::remove_file(s.folder().join(MARKER)).unwrap();
        let folder = s.folder().to_path_buf();
        assert!(matches!(s.discard(), Discard::Kept { .. }));
        assert!(folder.exists());

        let s = ScratchFolder::create(&real(&p)).unwrap();
        let real = p.path().join("real-marker");
        fs::copy(s.folder().join(MARKER), &real).unwrap();
        fs::remove_file(s.folder().join(MARKER)).unwrap();
        std::os::unix::fs::symlink(&real, s.folder().join(MARKER)).unwrap();
        let folder = s.folder().to_path_buf();
        assert!(matches!(s.discard(), Discard::Kept { reason, .. } if reason.contains("marker")));
        assert!(folder.exists() && real.exists());
    }

    #[test]
    fn keeps_everything_when_the_folder_was_replaced() {
        let p = parent();
        let s = ScratchFolder::create(&real(&p)).unwrap();
        let folder = s.folder().to_path_buf();
        let token = fs::read_to_string(folder.join(MARKER)).unwrap();
        // Replace the folder with another one holding a copy of the marker.
        fs::rename(&folder, p.path().join("moved-away")).unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join(MARKER), token).unwrap();
        fs::write(folder.join("someone-elses.txt"), b"x").unwrap();
        assert!(
            matches!(s.discard(), Discard::Kept { reason, .. } if reason.contains("not the one"))
        );
        assert!(folder.join("someone-elses.txt").exists());
        assert!(p.path().join("moved-away/scratch").exists());
    }

    #[test]
    fn refuses_an_unsafe_parent() {
        assert!(ScratchFolder::create(Path::new("relative")).is_err());
        let open = tempfile::tempdir().unwrap();
        fs::set_permissions(open.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            ScratchFolder::create(&real(&open))
                .unwrap_err()
                .contains("group or others")
        );
        let p = parent();
        let link = real(&p).join("link");
        let target = parent();
        std::os::unix::fs::symlink(real(&target), &link).unwrap();
        // A link as the parent itself: refused by the real-path check, which
        // now runs before the directory check.
        assert!(
            ScratchFolder::create(&link)
                .unwrap_err()
                .contains("not its real path")
        );
        // A file as the parent: still refused as not a real directory.
        let file = real(&p).join("file");
        fs::write(&file, b"").unwrap();
        assert!(
            ScratchFolder::create(&file)
                .unwrap_err()
                .contains("not a real directory")
        );
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
        // A link further up the path is refused too.
        fs::create_dir(real(&target).join("inner")).unwrap();
        let through = link.join("inner");
        assert!(
            ScratchFolder::create(&through)
                .unwrap_err()
                .contains("not its real path")
        );
        assert_eq!(
            fs::read_dir(real(&target).join("inner")).unwrap().count(),
            0
        );
    }

    #[test]
    fn mount_points_are_recognised() {
        assert_eq!(is_mount_root(Path::new("/")), Ok(true));
        let p = parent();
        assert_eq!(is_mount_root(&real(&p)), Ok(false));
    }

    #[test]
    fn a_fifo_in_place_of_the_marker_does_not_hang_and_keeps_everything() {
        use std::os::unix::ffi::OsStrExt;
        let p = parent();
        let s = ScratchFolder::create(&real(&p)).unwrap();
        let marker = s.folder().join(MARKER);
        fs::remove_file(&marker).unwrap();
        let c = std::ffi::CString::new(marker.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let folder = s.folder().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(s.discard()).unwrap());
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("discard hung on a FIFO marker");
        assert!(matches!(result, Discard::Kept { reason, .. } if reason.contains("marker")));
        assert!(folder.join("scratch").exists());
    }

    #[test]
    fn a_delete_that_stops_part_way_is_reported_as_partly_removed() {
        let p = parent();
        let s = ScratchFolder::create(&real(&p)).unwrap();
        let locked = s.scratch().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("stuck.srm"), b"x").unwrap();
        // Readable (so the survey passes) but not writable: its file cannot go.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        let folder = s.folder().to_path_buf();
        let result = s.discard();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        match result {
            Discard::PartlyRemoved {
                folder: f,
                reason,
                remaining,
            } => {
                assert_eq!(f, folder);
                assert!(reason.contains("part way"), "{reason}");
                assert!(remaining.unwrap().files >= 1, "stuck.srm is left");
            }
            other => panic!("{other:?}"),
        }
        assert!(locked.join("stuck.srm").exists());
    }

    #[test]
    fn a_folder_never_discarded_is_kept() {
        let p = parent();
        let s = ScratchFolder::create(&real(&p)).unwrap();
        let folder = s.folder().to_path_buf();
        drop(s);
        assert!(folder.join(MARKER).exists());
    }
}
