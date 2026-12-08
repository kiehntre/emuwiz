//! The xemu project's official blank, formatted Xbox hard-disk image, kept
//! read-only in EmuWiz's data folder for sessions that start fresh.
//!
//! The image is published by the xemu project as free of copyrighted
//! content (xemu.app/docs/required-files; it is not a BIOS). EmuWiz does not
//! fetch it: the only download route in this crate (`emulator_download`) is
//! for curated AppImages and validates its bytes as an AppImage, so it is
//! not reused here. The person, or a downloader they run, supplies the file;
//! [`store_supplied`] accepts it only when its size and SHA-256 are the
//! pinned ones, as the published `.zip` or as the `.qcow2` inside it.
//!
//! The stored copy is created under a private name and given its final
//! name by a link that refuses an existing name; it is never overwritten,
//! and nothing but that private name is ever removed. Sessions must not
//! write to it: use it as the backing file of an overlay or with
//! `-snapshot`. [`stored`] verifies it again before handing it out.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Where the pinned file is published (release 1.0, 2020-10-22).
pub const SOURCE_URL: &str =
    "https://github.com/xemu-project/xemu-hdd-image/releases/download/1.0/xbox_hdd.qcow2.zip";
/// Folder inside EmuWiz's data folder, and the stored file's name.
pub const FOLDER: &str = "xemu-blank-hdd";
pub const FILE_NAME: &str = "xbox_hdd.qcow2";

/// The exact bytes accepted: the image, and the archive it is published in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin {
    pub qcow2_sha256: &'static str,
    pub qcow2_bytes: u64,
    pub zip_sha256: &'static str,
    pub zip_bytes: u64,
}

/// Release 1.0, hashed from the official download on 2026-12-04 (the
/// project publishes no digest of its own). An 8 GiB qcow2 image.
pub const OFFICIAL: Pin = Pin {
    qcow2_sha256: "eb35d069715dfc0d37cfac086a0b73a89a02e8f12519cd8eda82ad479d1a4eed",
    qcow2_bytes: 4_521_984,
    zip_sha256: "d9f5a4c1224ff24cf9066067bda70cc8b9c874ea22b9c542eb2edbfc4621bb39",
    zip_bytes: 68_552,
};

#[derive(Debug, PartialEq, Eq)]
pub enum BlankHddError {
    /// A link, a folder, a device: only a regular file is read.
    NotARegularFile(PathBuf),
    /// Neither the image's size nor the archive's; nothing was hashed.
    WrongSize {
        actual: u64,
    },
    /// The right size, but not the pinned bytes.
    WrongHash,
    /// The pinned archive did not hold the pinned image.
    ArchiveUnreadable(String),
    /// Something else is at the stored image's name; it is left alone.
    StoreOccupied(PathBuf),
    Io(String),
}

impl std::fmt::Display for BlankHddError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotARegularFile(path) => {
                write!(f, "{} is not a regular file", path.display())
            }
            Self::WrongSize { actual } => write!(
                f,
                "this is not the official blank xemu hard-disk image (its size is {actual} bytes)"
            ),
            Self::WrongHash => f.write_str(
                "this is not the official blank xemu hard-disk image (its SHA-256 differs)",
            ),
            Self::ArchiveUnreadable(detail) => {
                write!(f, "the image could not be read from the archive: {detail}")
            }
            Self::StoreOccupied(path) => write!(
                f,
                "{} already exists and is not the official blank image; it was left as it is",
                path.display()
            ),
            Self::Io(detail) => f.write_str(detail),
        }
    }
}
impl std::error::Error for BlankHddError {}

/// What [`store_supplied`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stored {
    New(PathBuf),
    /// The verified image was already there; nothing was written.
    AlreadyThere(PathBuf),
}

impl Stored {
    pub fn path(&self) -> &Path {
        match self {
            Self::New(path) | Self::AlreadyThere(path) => path,
        }
    }
}

fn io(path: &Path, error: impl std::fmt::Display) -> BlankHddError {
    BlankHddError::Io(format!("{}: {error}", path.display()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Reads a regular file (no link followed) whose size is one of `sizes`.
fn read_exact_size(path: &Path, sizes: &[u64]) -> Result<Vec<u8>, BlankHddError> {
    let not_regular = || BlankHddError::NotARegularFile(path.to_path_buf());
    let on_disk = fs::symlink_metadata(path).map_err(|error| io(path, error))?;
    if !on_disk.is_file() {
        return Err(not_regular());
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| io(path, error))?;
    let metadata = file.metadata().map_err(|error| io(path, error))?;
    if !metadata.is_file() {
        return Err(not_regular());
    }
    if !sizes.contains(&metadata.len()) {
        return Err(BlankHddError::WrongSize {
            actual: metadata.len(),
        });
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(metadata.len() + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io(path, error))?;
    if bytes.len() as u64 != metadata.len() {
        return Err(BlankHddError::WrongSize {
            actual: bytes.len() as u64,
        });
    }
    Ok(bytes)
}

/// The pinned image's bytes from a supplied file, or why it is not that.
fn verified_image(supplied: &Path, pin: &Pin) -> Result<Vec<u8>, BlankHddError> {
    let bytes = read_exact_size(supplied, &[pin.qcow2_bytes, pin.zip_bytes])?;
    let hash = sha256_hex(&bytes);
    if bytes.len() as u64 == pin.qcow2_bytes && hash == pin.qcow2_sha256 {
        return Ok(bytes);
    }
    if bytes.len() as u64 != pin.zip_bytes || hash != pin.zip_sha256 {
        return Err(BlankHddError::WrongHash);
    }
    let unreadable =
        |error: &dyn std::fmt::Display| BlankHddError::ArchiveUnreadable(error.to_string());
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|error| unreadable(&error))?;
    let member = archive
        .by_name(FILE_NAME)
        .map_err(|error| unreadable(&error))?;
    if member.size() != pin.qcow2_bytes {
        return Err(unreadable(&"the image inside has the wrong size"));
    }
    let mut image = Vec::with_capacity(pin.qcow2_bytes as usize);
    member
        .take(pin.qcow2_bytes + 1)
        .read_to_end(&mut image)
        .map_err(|error| unreadable(&error))?;
    if image.len() as u64 != pin.qcow2_bytes || sha256_hex(&image) != pin.qcow2_sha256 {
        return Err(BlankHddError::WrongHash);
    }
    Ok(image)
}

/// Where the image is kept under EmuWiz's data folder.
pub fn stored_path(data_dir: &Path) -> PathBuf {
    data_dir.join(FOLDER).join(FILE_NAME)
}

fn stored_with(data_dir: &Path, pin: &Pin) -> Option<PathBuf> {
    let path = stored_path(data_dir);
    let bytes = read_exact_size(&path, &[pin.qcow2_bytes]).ok()?;
    (sha256_hex(&bytes) == pin.qcow2_sha256).then_some(path)
}

/// The stored blank image, only if it is there and still exactly the pinned
/// bytes (hashed again on every call; it is 4.5 MB).
pub fn stored(data_dir: &Path) -> Option<PathBuf> {
    stored_with(data_dir, &OFFICIAL)
}

/// [`stored`] in EmuWiz's own data folder.
pub fn stored_default() -> Option<PathBuf> {
    stored(&crate::app_dirs::data_dir().ok()?)
}

/// Verifies `supplied` (the published `.zip`, or the `.qcow2` from it)
/// against the pinned size and SHA-256 and keeps the image read-only at
/// [`stored_path`]. The supplied file is only read. Nothing existing is
/// overwritten: a verified image already there is reported as
/// [`Stored::AlreadyThere`], anything else as
/// [`BlankHddError::StoreOccupied`].
pub fn store_supplied(supplied: &Path, data_dir: &Path) -> Result<Stored, BlankHddError> {
    store_with(supplied, data_dir, &OFFICIAL)
}

/// [`store_supplied`] into EmuWiz's own data folder.
pub fn store_supplied_default(supplied: &Path) -> Result<Stored, BlankHddError> {
    let data_dir =
        crate::app_dirs::data_dir().map_err(|error| BlankHddError::Io(error.to_string()))?;
    store_supplied(supplied, &data_dir)
}

/// Makes staging names unique within this process.
static STAGING_SERIAL: AtomicU64 = AtomicU64::new(0);

fn store_with(supplied: &Path, data_dir: &Path, pin: &Pin) -> Result<Stored, BlankHddError> {
    let image = verified_image(supplied, pin)?;
    let destination = stored_path(data_dir);
    let folder = data_dir.join(FOLDER);
    let already = |pin: &Pin| match fs::symlink_metadata(&destination) {
        Err(_) => Ok(None),
        Ok(_) => match stored_with(data_dir, pin) {
            Some(path) => Ok(Some(Stored::AlreadyThere(path))),
            None => Err(BlankHddError::StoreOccupied(destination.clone())),
        },
    };
    if let Some(there) = already(pin)? {
        return Ok(there);
    }
    fs::create_dir_all(&folder).map_err(|error| io(&folder, error))?;
    if !fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(BlankHddError::StoreOccupied(folder));
    }
    let staging = folder.join(format!(
        ".{FILE_NAME}.emuwiz-partial-{}-{}",
        std::process::id(),
        STAGING_SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&staging)
        .map_err(|error| io(&staging, error))?;
    let published = file
        .write_all(&image)
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o444)))
        .and_then(|()| file.sync_all())
        // A link refuses a name that is taken, so nothing is ever replaced.
        .and_then(|()| fs::hard_link(&staging, &destination));
    // Only the private name this call created; the stored image keeps its own.
    let _ = fs::remove_file(&staging);
    match published {
        Ok(()) => {
            let _ = fs::File::open(&folder).and_then(|folder| folder.sync_all());
            Ok(Stored::New(destination))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            already(pin)?.ok_or_else(|| io(&destination, error))
        }
        Err(error) => Err(io(&destination, error)),
    }
}

#[cfg(test)]
mod tests;
