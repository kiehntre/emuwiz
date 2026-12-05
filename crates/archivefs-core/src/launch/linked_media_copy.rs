//! A persistent, private working copy of a linked disk image.
//!
//! Some emulators write a game's saves straight into its disk image and have
//! no way to put them elsewhere (measured: Amiberry 8.5.0 writes a plain ADF
//! in place, with or without its write-protect option). A linked image is an
//! original EmuWiz never changes, so such an emulator is never given it. It is
//! given a copy instead, made once and then kept: what the game saves is
//! there again the next time, and the original keeps its bytes.
//!
//! This is the file-sized sibling of the linked DOS folder layer
//! ([`super::dosbox_overlay`]) and shares its rules and helpers.
//!
//! # Layout
//!
//! `<data folder>/linked-media/<key>/`, where `<key>` is the first 16 hex
//! digits of the SHA-256 of the library path:
//!
//! - `media/<file name>` the copy the emulator is started with (read-write);
//! - `row.txt`     which game this belongs to: the library path, the original
//!   (path, device, inode, size, modification time) and the SHA-256 the
//!   original had when the copy was made or last confirmed;
//! - `journal.log` one line for everything EmuWiz did to this folder.
//!
//! # Rules
//!
//! - The copy follows the game: it is found again under the library path, or
//!   by the same original (path, or device and inode) when the library path
//!   changed, and is then brought over. A second copy is never made beside
//!   one that belongs to the game.
//! - An original whose content is no longer what the copy was made from is
//!   never silently used or replaced: [`MediaCopyStore::open`] answers
//!   [`CopyRefusal::OriginalChanged`], and the player chooses
//!   ([`MediaCopyStore::keep_saved_copy`] or
//!   [`MediaCopyStore::start_again_from_original`]).
//! - Nothing is ever deleted. A reset and a replaced copy are moved aside in
//!   the same folder and journalled.

use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::dosbox_overlay::{absolute_and_plain, journal, move_aside, private_folder};
use crate::dat::rename_apply::rename_noreplace;

const STORE_FOLDER: &str = "linked-media";
const RECORD_FILE: &str = "row.txt";
const MEDIA_FOLDER: &str = "media";
/// Kept free on the data folder's filesystem after a copy is made.
const RESERVE_BYTES: u64 = 64 * 1024 * 1024;

/// The original a copy belongs to, as `stat` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginalFile {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified_ns: i128,
}

impl OriginalFile {
    /// `path` must be the real file (a link already resolved by the shared
    /// link gate). Only `stat` is used.
    pub fn inspect(path: &Path) -> Result<Self, String> {
        let metadata = std::fs::symlink_metadata(path)
            .map_err(|error| format!("{} is unavailable: {error}", path.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(format!("{} is not a real file", path.display()));
        }
        Ok(Self {
            path: path.to_path_buf(),
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified_ns: i128::from(metadata.mtime()) * 1_000_000_000
                + i128::from(metadata.mtime_nsec()),
        })
    }

    fn same_file(&self, other: &Self) -> bool {
        self.path == other.path || (self.device == other.device && self.inode == other.inode)
    }
}

/// What `row.txt` says.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    row: PathBuf,
    original: OriginalFile,
    sha256: String,
}

impl Record {
    fn render(&self) -> Result<String, String> {
        let text = |path: &Path| {
            path.to_str()
                .filter(|text| !text.contains(['\n', '\r']))
                .map(str::to_owned)
                .ok_or_else(|| {
                    format!(
                        "{} cannot be recorded (its name is not plain text)",
                        path.display()
                    )
                })
        };
        Ok(format!(
            "row={}\nreal={}\ndevice={}\ninode={}\nsize={}\nmodified_ns={}\nsha256={}\n",
            text(&self.row)?,
            text(&self.original.path)?,
            self.original.device,
            self.original.inode,
            self.original.size,
            self.original.modified_ns,
            self.sha256
        ))
    }

    fn parse(text: &str) -> Option<Self> {
        let field = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        };
        Some(Self {
            row: PathBuf::from(field("row")?),
            original: OriginalFile {
                path: PathBuf::from(field("real")?),
                device: field("device")?.parse().ok()?,
                inode: field("inode")?.parse().ok()?,
                size: field("size")?.parse().ok()?,
                modified_ns: field("modified_ns")?.parse().ok()?,
            },
            sha256: field("sha256")?.to_owned(),
        })
    }

    fn read(folder: &Path) -> Option<Self> {
        let path = folder.join(RECORD_FILE);
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if !metadata.is_file() || metadata.len() > 64 * 1024 {
            return None;
        }
        Self::parse(&std::fs::read_to_string(path).ok()?)
    }

    /// Replaces EmuWiz's own `row.txt`: written and synced under a second
    /// name, then renamed over the old record.
    fn write(&self, folder: &Path) -> Result<(), String> {
        let rendered = self.render()?;
        let staged = folder.join(format!("{RECORD_FILE}.new"));
        let failed =
            |error: std::io::Error| format!("the copy's record could not be written: {error}");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&staged)
            .map_err(failed)?;
        file.write_all(rendered.as_bytes()).map_err(failed)?;
        file.sync_all().map_err(failed)?;
        std::fs::rename(&staged, folder.join(RECORD_FILE)).map_err(failed)
    }
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SHA-256 of the original, read without following a link.
fn sha256_of(path: &Path) -> Result<String, String> {
    let failed = |error: std::io::Error| format!("{} could not be read: {error}", path.display());
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(failed)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(failed)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hex(hash.finalize().as_slice()))
}

/// Free bytes on the filesystem holding `folder`, for an unprivileged user.
fn free_bytes(folder: &Path) -> Result<u64, String> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes())
        .map_err(|_| format!("{} is not a usable path", folder.display()))?;
    // SAFETY: all-zero is a valid `statvfs`.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a valid NUL-terminated string and `stats` is a
    // writable, correctly sized struct.
    if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
        return Err(format!(
            "free space at {} is unknown: {}",
            folder.display(),
            std::io::Error::last_os_error()
        ));
    }
    fn widen<T: Into<u64>>(value: T) -> u64 {
        value.into()
    }
    Ok(widen(stats.f_bavail).saturating_mul(widen(stats.f_frsize)))
}

/// One game's working copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaCopy {
    pub folder: PathBuf,
    /// The file the emulator is started with.
    pub file: PathBuf,
}

impl MediaCopy {
    /// "Reset this game's changes": moves the copy (with everything saved on
    /// it) aside as `media.reset-<time>` in the same folder. The next start
    /// copies the original again. Nothing is deleted. Returns where the copy
    /// went, or `None` when there was none.
    pub fn reset(&self) -> Result<Option<PathBuf>, String> {
        let media = self.folder.join(MEDIA_FOLDER);
        if std::fs::symlink_metadata(&self.file).is_err() {
            return Ok(None);
        }
        journal(&self.folder, "reset requested: moving the copy aside")?;
        let kept = move_aside(&media, "media.reset")?;
        journal(
            &self.folder,
            &format!("reset: the copy was moved to {}", kept.display()),
        )?;
        Ok(Some(kept))
    }
}

/// Why no copy can be handed to the emulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyRefusal {
    /// The original's content is not what this game's copy was made from.
    /// Nothing was changed; the player chooses what happens to the copy.
    OriginalChanged { copy: MediaCopy, reason: String },
    /// Anything else, as a plain sentence. Nothing was started.
    Other(String),
}

impl CopyRefusal {
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::OriginalChanged { reason, .. } | Self::Other(reason) => reason,
        }
    }
}

impl From<String> for CopyRefusal {
    fn from(reason: String) -> Self {
        Self::Other(reason)
    }
}

/// Where the copies are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaCopyStore {
    root: PathBuf,
}

impl MediaCopyStore {
    /// `<EmuWiz data folder>/linked-media`.
    pub fn in_data_dir() -> Result<Self, String> {
        let data = crate::app_dirs::data_dir()
            .map_err(|error| format!("EmuWiz's data folder is unknown: {error}"))?;
        Ok(Self::at(data.join(STORE_FOLDER)))
    }

    #[must_use]
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn key(row: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let digest = Sha256::digest(row.as_os_str().as_bytes());
        digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    fn copy_at(folder: PathBuf, row: &Path) -> Result<MediaCopy, String> {
        let name = row
            .file_name()
            .ok_or_else(|| format!("{} has no file name", row.display()))?;
        Ok(MediaCopy {
            file: folder.join(MEDIA_FOLDER).join(name),
            folder,
        })
    }

    /// The folder that already belongs to this game: the one under the
    /// library path's own key, or else one made from the same original.
    fn belonging(&self, row: &Path, original: &OriginalFile) -> Option<(PathBuf, Record)> {
        let own = self.root.join(Self::key(row));
        if let Some(record) = Record::read(&own) {
            return Some((own, record));
        }
        let mut found: Vec<_> = std::fs::read_dir(&self.root)
            .ok()?
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| Some((entry.path(), Record::read(&entry.path())?)))
            .filter(|(_, record)| record.original.same_file(original))
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found
            .into_iter()
            .max_by_key(|(_, record)| record.original.path == original.path)
    }

    /// Read-only: the game's copy when it has one. Nothing is created,
    /// renamed or written.
    #[must_use]
    pub fn existing(&self, row: &Path, original: &OriginalFile) -> Option<MediaCopy> {
        let (folder, _) = self.belonging(row, original)?;
        let copy = Self::copy_at(folder, row).ok()?;
        std::fs::symlink_metadata(&copy.file)
            .is_ok_and(|metadata| metadata.is_file())
            .then_some(copy)
    }

    fn prepare_root(&self) -> Result<(), String> {
        if let Some(parent) = self.root.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{} could not be created: {error}", parent.display()))?;
        }
        private_folder(&self.root)
    }

    /// Copies the original into `copy.file`, never onto anything that exists,
    /// and returns the SHA-256 of what was read. Refuses when the data folder
    /// would be left short of space.
    fn make_copy(&self, original: &OriginalFile, copy: &MediaCopy) -> Result<String, String> {
        let media = copy.folder.join(MEDIA_FOLDER);
        private_folder(&media)?;
        let free = free_bytes(&media)?;
        if free < original.size.saturating_add(RESERVE_BYTES) {
            return Err(format!(
                "there is not enough free space in EmuWiz's data folder to keep this game's \
                 saves apart from the original ({} MiB needed, {} MiB free at {})",
                original
                    .size
                    .saturating_add(RESERVE_BYTES)
                    .div_ceil(1024 * 1024),
                free / (1024 * 1024),
                self.root.display()
            ));
        }
        let failed = |what: &str, error: std::io::Error| {
            format!("this game's copy could not be {what}: {error}")
        };
        let mut source = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&original.path)
            .map_err(|error| format!("{} could not be read: {error}", original.path.display()))?;
        let staged = media.join(".copying");
        let mut target = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&staged)
            .map_err(|error| failed("made", error))?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0u8; 1024 * 1024];
        loop {
            let read = source.read(&mut buffer).map_err(|error| {
                format!("{} could not be read: {error}", original.path.display())
            })?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
            target
                .write_all(&buffer[..read])
                .map_err(|error| failed("written", error))?;
        }
        target
            .sync_all()
            .map_err(|error| failed("written", error))?;
        drop(target);
        // The original must not have changed while it was being copied.
        if OriginalFile::inspect(&original.path)? != *original {
            return Err(format!(
                "{} changed while it was being copied; nothing was started",
                original.path.display()
            ));
        }
        rename_noreplace(&staged, &copy.file)
            .map_err(|error| format!("this game's copy could not be put in place: {error}"))?;
        Ok(hex(hash.finalize().as_slice()))
    }

    /// The game's working copy, ready to be started. First start: the
    /// original is copied. Later starts: the same copy, with what was saved
    /// on it. `row` is the library path, `original` the real file it leads to.
    pub fn open(&self, row: &Path, original: &OriginalFile) -> Result<MediaCopy, CopyRefusal> {
        absolute_and_plain(row, "the library path")?;
        absolute_and_plain(&original.path, "the original")?;
        self.prepare_root()?;
        let own = self.root.join(Self::key(row));
        let copy = Self::copy_at(own.clone(), row)?;
        let Some((folder, mut record)) = self.belonging(row, original) else {
            private_folder(&own)?;
            let unrecorded = own.join(MEDIA_FOLDER);
            if std::fs::symlink_metadata(&unrecorded).is_ok() {
                // Left by a start that never finished: kept, under a new name.
                let kept = move_aside(&unrecorded, "media.unrecorded")?;
                journal(
                    &own,
                    &format!("an unrecorded copy was moved to {}", kept.display()),
                )?;
            }
            journal(
                &own,
                &format!(
                    "created for {} from {}",
                    row.display(),
                    original.path.display()
                ),
            )?;
            let sha256 = self.make_copy(original, &copy)?;
            Record {
                row: row.to_path_buf(),
                original: original.clone(),
                sha256,
            }
            .write(&own)?;
            return Ok(copy);
        };
        // Is the original still what the copy was made from? Size and time
        // first; the content is read only when they do not settle it.
        let unchanged = record.original.same_file(original)
            && record.original.size == original.size
            && record.original.modified_ns == original.modified_ns;
        if !unchanged && sha256_of(&original.path)? != record.sha256 {
            let kept = Self::copy_at(folder.clone(), &record.row)?;
            return Err(CopyRefusal::OriginalChanged {
                copy: kept,
                reason: format!(
                    "the original this game's saved copy was made from has changed or been \
                     replaced ({}). Your saved copy has not been touched. Choose whether to \
                     keep playing your saved copy or to start again from the new original",
                    original.path.display()
                ),
            });
        }
        if folder != own {
            journal(
                &folder,
                &format!(
                    "adopted: the same original {} is now at library path {}",
                    original.path.display(),
                    row.display()
                ),
            )?;
            rename_noreplace(&folder, &own).map_err(|error| {
                format!(
                    "this game's saved copy at {} could not be brought over: {error}",
                    folder.display()
                )
            })?;
        }
        // The copy keeps the name it has; a renamed library row gets the
        // copy under its new name.
        let old = Self::copy_at(own.clone(), &record.row)?;
        if old.file != copy.file && std::fs::symlink_metadata(&old.file).is_ok() {
            rename_noreplace(&old.file, &copy.file)
                .map_err(|error| format!("this game's saved copy could not be renamed: {error}"))?;
            journal(&own, &format!("renamed the copy for {}", row.display()))?;
        }
        if std::fs::symlink_metadata(&copy.file).is_err() {
            // Reset earlier: a fresh copy of the same original.
            journal(&own, "copied the original again after a reset")?;
            record.sha256 = self.make_copy(original, &copy)?;
        }
        let current = Record {
            row: row.to_path_buf(),
            original: original.clone(),
            sha256: record.sha256.clone(),
        };
        if Record::read(&own).as_ref() != Some(&current) {
            current.write(&own)?;
        }
        let metadata = std::fs::symlink_metadata(&copy.file)
            .map_err(|error| format!("this game's saved copy is unavailable: {error}"))?;
        if !metadata.is_file() {
            return Err(CopyRefusal::Other(format!(
                "{} is not a regular file; nothing was started",
                copy.file.display()
            )));
        }
        Ok(copy)
    }

    /// The player's answer to [`CopyRefusal::OriginalChanged`]: keep playing
    /// the saved copy. The copy is not touched; its record now names the new
    /// original, so the question is not asked again for it.
    pub fn keep_saved_copy(
        &self,
        row: &Path,
        original: &OriginalFile,
    ) -> Result<MediaCopy, String> {
        let (folder, record) = self
            .belonging(row, original)
            .ok_or("this game has no saved copy")?;
        let sha256 = sha256_of(&original.path)?;
        journal(
            &folder,
            &format!(
                "kept the saved copy: the original is now {} (was {})",
                original.path.display(),
                record.original.path.display()
            ),
        )?;
        Record {
            row: record.row,
            original: original.clone(),
            sha256,
        }
        .write(&folder)?;
        self.open(row, original)
            .map_err(|refusal| refusal.reason().to_owned())
    }

    /// The other answer: start again from the new original. The saved copy is
    /// moved aside in the same folder (never deleted) and a new copy is made.
    /// Returns the new copy and where the old one went.
    pub fn start_again_from_original(
        &self,
        row: &Path,
        original: &OriginalFile,
    ) -> Result<(MediaCopy, Option<PathBuf>), String> {
        let (folder, record) = self
            .belonging(row, original)
            .ok_or("this game has no saved copy")?;
        let media = folder.join(MEDIA_FOLDER);
        let kept = if std::fs::symlink_metadata(&media).is_ok() {
            journal(
                &folder,
                &format!(
                    "starting again from {}: moving the saved copy aside",
                    original.path.display()
                ),
            )?;
            Some(move_aside(&media, "media.replaced")?)
        } else {
            None
        };
        let copy = Self::copy_at(folder.clone(), &record.row)?;
        let sha256 = self.make_copy(original, &copy)?;
        Record {
            row: record.row,
            original: original.clone(),
            sha256,
        }
        .write(&folder)?;
        journal(&folder, "a new copy of the original was made")?;
        let copy = self
            .open(row, original)
            .map_err(|refusal| refusal.reason().to_owned())?;
        Ok((copy, kept))
    }
}

#[cfg(test)]
mod tests;
