//! A linked DOS game on a computer that cannot layer changes over a linked
//! folder: the game is played from a copy of its folder that EmuWiz keeps.
//!
//! A linked game's original folder is never written. Where the computer can
//! put a private writable layer over it (see [`super::dosbox_sandbox`]:
//! bubblewrap's own overlay, or the mount step), nothing is copied. Where
//! neither works (found by trying, never from a system name), the player is
//! told the size and the place once and confirms, and EmuWiz then keeps its
//! own copy of the game folder:
//!
//! ```text
//! <data>/dos-overlays/<key>/copy/        the whole game folder, writable
//! <data>/dos-overlays/<key>/mechanism.txt   "folder-copy"
//! ```
//!
//! in the game's existing folder of kept changes, found again by the same
//! rules as a layer. The sandbox shows the copy at the game folder's own
//! path, as its one writable bind. A game that started on a copy stays on
//! its copy; a game whose changes are kept as a layer is never moved to a
//! copy (its saves are in the layer).
//!
//! The copy is made beside its final place and renamed in, so a copy that
//! was cancelled or failed is never played. The original is only read.
//! Reset and "Earlier saved disks" move the copy aside like a layer's
//! changes; nothing is deleted.

use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::dosbox_overlay::GameOverlay;

/// The word recorded in the game's `mechanism.txt`.
pub const WORD: &str = "folder-copy";

/// The copy's folder inside the game's folder of kept changes.
pub const COPY_FOLDER: &str = "copy";

/// Most files and folders one game folder may hold to be copied.
pub const MAX_ENTRIES: u64 = 200_000;

/// Space that must stay free on the drive after the copy.
pub const FREE_SPACE_RESERVE: u64 = 1_000_000_000;

/// What the page says where neither way of layering works and there is no
/// copy yet.
pub const HOW_TO: &str = "EmuWiz can keep its own copy of this game instead: use \"Make a copy\" on the \
                          game's DOSBox page";

const CANCELLED: &str = "The copy was cancelled. Nothing was kept and the original was not changed";

/// The copies this EmuWiz is making now, by their unfinished folder: such a
/// folder is never offered for removal while its copy runs.
static RUNNING_COPIES: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn running_copies() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    RUNNING_COPIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Marks one copy as running until it is dropped.
struct RunningCopy(PathBuf);

impl RunningCopy {
    fn start(stage: &Path) -> Self {
        running_copies().push(stage.to_path_buf());
        Self(stage.to_path_buf())
    }
}

impl Drop for RunningCopy {
    fn drop(&mut self) {
        running_copies().retain(|stage| stage != &self.0);
    }
}

/// The start of an unfinished copy's folder name: `copy.partial-<process
/// id>-<time>`.
pub const PARTIAL_PREFIX: &str = "copy.partial-";

/// Whether the unfinished copy at `stage` is being made now: by this EmuWiz,
/// or by another EmuWiz process that is still alive (its process id is in
/// the folder's name). Then it is left alone.
#[must_use]
pub fn copy_is_running(stage: &Path) -> bool {
    if running_copies().iter().any(|running| running == stage) {
        return true;
    }
    stage
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(PARTIAL_PREFIX))
        .and_then(|rest| rest.split('-').next())
        .and_then(|pid| pid.parse::<u32>().ok())
        .is_some_and(|pid| {
            pid != std::process::id() && Path::new("/proc").join(pid.to_string()).exists()
        })
}

/// How much a game folder holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderSize {
    pub files: u64,
    pub bytes: u64,
}

enum Entry {
    Folder(PathBuf),
    File(PathBuf, u64),
}

/// Every folder and file under `real`, by its path inside it, folders before
/// what they hold. Names and sizes only. Refuses anything that is neither (a
/// link, a device): it could not be copied faithfully.
fn entries(real: &Path, cancel: &AtomicBool) -> Result<Vec<Entry>, String> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(inside) = pending.pop() {
        let dir = real.join(&inside);
        let listing = std::fs::read_dir(&dir)
            .map_err(|error| format!("{} cannot be read: {error}", dir.display()))?;
        for entry in listing {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.into());
            }
            let entry =
                entry.map_err(|error| format!("{} cannot be read: {error}", dir.display()))?;
            let path = inside.join(entry.file_name());
            let about = std::fs::symlink_metadata(entry.path())
                .map_err(|error| format!("{} cannot be read: {error}", entry.path().display()))?;
            if about.is_dir() {
                found.push(Entry::Folder(path.clone()));
                pending.push(path);
            } else if about.is_file() {
                found.push(Entry::File(path, about.len()));
            } else {
                return Err(format!(
                    "{} is neither a file nor a folder, so the game folder cannot be copied",
                    entry.path().display()
                ));
            }
            if found.len() as u64 > MAX_ENTRIES {
                return Err(format!(
                    "the game folder holds more than {MAX_ENTRIES} files and folders"
                ));
            }
        }
    }
    Ok(found)
}

fn size_of(entries: &[Entry]) -> FolderSize {
    let mut size = FolderSize { files: 0, bytes: 0 };
    for entry in entries {
        if let Entry::File(_, bytes) = entry {
            size.files += 1;
            size.bytes += bytes;
        }
    }
    size
}

/// How much the game folder `real` holds. Reads names and sizes only.
pub fn measure(real: &Path, cancel: &AtomicBool) -> Result<FolderSize, String> {
    entries(real, cancel).map(|found| size_of(&found))
}

/// Bytes available on the filesystem holding `folder`.
pub fn free_bytes(folder: &Path) -> Result<u64, String> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(folder.as_os_str().as_bytes())
        .map_err(|_| "the folder's path contains NUL".to_owned())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `name` is a valid C string and statvfs fills its fixed-size output.
    if unsafe { libc::statvfs(name.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(format!(
            "free space cannot be checked: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: statvfs returned 0, so the structure is initialised.
    let stats = unsafe { stats.assume_init() };
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

/// "1.2 GB", "340 MB", "12 KB".
#[must_use]
pub fn size_words(bytes: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "KB")];
    for (unit, name) in UNITS {
        if bytes >= unit {
            let tenths = bytes.saturating_mul(10) / unit;
            return format!("{}.{} {name}", tenths / 10, tenths % 10);
        }
    }
    format!("{bytes} bytes")
}

/// What the player is told, once, before the first copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOffer {
    pub size: FolderSize,
    /// Where the copy will be.
    pub destination: PathBuf,
    /// Free space on the destination's drive now.
    pub free_bytes: u64,
}

impl CopyOffer {
    /// The sentence the player confirms.
    #[must_use]
    pub fn sentence(&self) -> String {
        format!(
            "On this computer EmuWiz cannot keep your changes separate from a linked folder, so \
             it needs its own copy of this game to play it ({}, in {}). The original folder is \
             never changed.",
            size_words(self.size.bytes),
            self.destination.display()
        )
    }

    /// What the copy needs free: its size and the space that must stay free
    /// after it.
    #[must_use]
    pub fn needed_bytes(&self) -> u64 {
        self.size.bytes.saturating_add(FREE_SPACE_RESERVE)
    }

    /// Why the copy cannot be made, when space is short.
    #[must_use]
    pub fn space_refusal(&self) -> Option<String> {
        (self.free_bytes < self.needed_bytes()).then(|| {
            format!(
                "Not enough free space in {}: the copy needs {} and EmuWiz keeps 1 GB free, so {} is \
                 needed. {} is free.",
                self.destination.display(),
                size_words(self.size.bytes),
                size_words(self.needed_bytes()),
                size_words(self.free_bytes)
            )
        })
    }
}

/// The copy this game is played from, when it has one. A copy is only ever
/// renamed into this place whole, so its being there is the whole test.
#[must_use]
pub fn kept_copy(overlay: &GameOverlay) -> Option<PathBuf> {
    let copy = overlay.folder.join(COPY_FOLDER);
    std::fs::symlink_metadata(&copy)
        .is_ok_and(|about| about.is_dir())
        .then_some(copy)
}

/// Why a copy may not be started for this game, or `None`.
fn refusal(overlay: &GameOverlay) -> Option<String> {
    if overlay.has_changes() {
        return Some(
            "this game's saves are already kept as a layer of changes, which this computer \
             can no longer put over the game. They are not moved to a copy: nothing was changed"
                .into(),
        );
    }
    std::fs::symlink_metadata(overlay.folder.join(COPY_FOLDER))
        .is_ok()
        .then(|| "EmuWiz already keeps a copy of this game".into())
}

/// What the first copy of this game would take and where it would go. Reads
/// the original's names and sizes only; nothing is written.
pub fn offer(overlay: &GameOverlay, cancel: &AtomicBool) -> Result<CopyOffer, String> {
    if let Some(reason) = refusal(overlay) {
        return Err(reason);
    }
    Ok(CopyOffer {
        size: measure(&overlay.mount.real, cancel)?,
        destination: overlay.folder.join(COPY_FOLDER),
        free_bytes: free_bytes(&overlay.folder)?,
    })
}

/// Adds owner-write to a file of the kept copy (never to an original).
fn make_owner_writable(copy: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(copy)?.permissions();
    permissions.set_mode(permissions.mode() | 0o200);
    std::fs::set_permissions(copy, permissions)
}

/// Makes the kept copy of the game folder, after the player confirmed
/// [`CopyOffer::sentence`]. `progress` is told (bytes copied, bytes in all)
/// after every file; `cancel` stops it between files. Call it from a worker,
/// never from an interface thread: the original may be on slow or remote
/// storage.
///
/// The original is only read. A copy that is cancelled, fails or runs out of
/// space is taken away again (it is this call's own) and nothing is kept.
pub fn keep_copy(
    overlay: &GameOverlay,
    progress: &dyn Fn(u64, u64),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    if let Some(reason) = refusal(overlay) {
        return Err(reason);
    }
    let real = &overlay.mount.real;
    let found = entries(real, cancel)?;
    let offer = CopyOffer {
        size: size_of(&found),
        destination: overlay.folder.join(COPY_FOLDER),
        free_bytes: free_bytes(&overlay.folder)?,
    };
    if let Some(reason) = offer.space_refusal() {
        return Err(format!("{reason} Nothing was copied"));
    }
    let stage = overlay.folder.join(format!(
        "{PARTIAL_PREFIX}{}-{}",
        std::process::id(),
        super::dosbox_overlay::unix_seconds()
    ));
    let _running = RunningCopy::start(&stage);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&stage)
        .map_err(|error| format!("{} could not be created: {error}", stage.display()))?;
    let give_up = |why: String| {
        let _ = std::fs::remove_dir_all(&stage);
        why
    };
    let mut copied = 0u64;
    for entry in &found {
        if cancel.load(Ordering::Relaxed) {
            return Err(give_up(CANCELLED.into()));
        }
        match entry {
            Entry::Folder(inside) => {
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(stage.join(inside))
                    .map_err(|error| {
                        give_up(format!(
                            "{} could not be created: {error}. Nothing was kept",
                            inside.display()
                        ))
                    })?;
            }
            Entry::File(inside, _) => {
                let bytes =
                    std::fs::copy(real.join(inside), stage.join(inside)).map_err(|error| {
                        give_up(if error.raw_os_error() == Some(libc::ENOSPC) {
                            "The drive ran out of space while the game was being copied. \
                             Nothing was kept"
                                .into()
                        } else {
                            format!(
                                "{} could not be copied: {error}. Nothing was kept",
                                inside.display()
                            )
                        })
                    })?;
                // The kept copy is the game's own to write: a read-only file
                // in the original (mode 0444) must not stay unwritable here.
                // Only the copy's mode changes; the original is untouched.
                make_owner_writable(&stage.join(inside)).map_err(|error| {
                    give_up(format!(
                        "{} could not be prepared: {error}. Nothing was kept",
                        inside.display()
                    ))
                })?;
                copied = copied.saturating_add(bytes);
                progress(copied, offer.size.bytes);
            }
        }
    }
    crate::dat::rename_apply::rename_noreplace(&stage, &offer.destination).map_err(|error| {
        give_up(format!(
            "the copy could not be put in place: {error}. Nothing was kept"
        ))
    })?;
    overlay.note_mechanism(WORD)?;
    Ok(offer.destination)
}

/// Why the kept copy must not be started: one of the files the launch was
/// reviewed with is no longer, in the copy, what it is in the original
/// (`dosbox.conf`, the start program). `None` when they are the same bytes.
#[must_use]
pub fn copy_replaces_reviewed_file(
    copy: &Path,
    real: &Path,
    reviewed_files: &[&Path],
) -> Option<String> {
    for file in reviewed_files {
        let Ok(inside) = file.strip_prefix(real) else {
            return Some(format!("{} is not inside the game folder", file.display()));
        };
        let same = match (std::fs::read(file), std::fs::read(copy.join(inside))) {
            (Ok(original), Ok(kept)) => original == kept,
            _ => false,
        };
        if !same {
            return Some(format!(
                "in EmuWiz's kept copy of this game, {} is no longer what it is in the \
                 original, so what would start is not what was reviewed. Use \"Reset this \
                 game's changes\" to set the copy aside, then check again",
                inside.display()
            ));
        }
    }
    None
}

#[cfg(test)]
#[path = "dosbox_folder_copy_tests.rs"]
mod tests;
