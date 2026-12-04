//! Large files: a read-only original read in sections, with edits held in a
//! bounded overlay.
//!
//! A [`SectionedDocument`] never loads its whole file. The original is read
//! through one handle, opened once under the shared safe-read policy, a
//! window at a time; every read first checks that the file has not changed
//! on disk since it was opened. Edits are kept as copies of the 4 KiB pages
//! they touch, up to [`MAX_OVERLAY_BYTES`], so memory stays bounded however
//! large the file is (a ROM, a save state, an ISO or BIN disc image).
//!
//! Like [`super::document::HexDocument`], the size never changes and the
//! original is never written: what leaves the document is a new file (a
//! copy or a patch) created where nothing exists yet. Patches reuse the
//! workshop's encoder; past [`MAX_DOCUMENT_BYTES`] only BPS is built, and it
//! is proved by decoding it again against both files in one streamed pass.

use super::checksums::{Checksums, Summer};
use super::document::{HexError, MAX_DOCUMENT_BYTES, open_refusal};
use super::patch_export::{
    self, BPS_SOURCE_READ, BPS_TARGET_READ, IPS_LIMIT, PatchExportError, PatchKind,
};
use crate::identity_source::hashing::Crc32;
use crate::memory_card_manager::write_new_file;
use crate::safe_read::{TrustedRoots, open_bounded_read};
use crate::save_editor::diff;
use crate::standalone_patch::{self, MAX_DECLARED_OUTPUT_BYTES, read_var};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::Write;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Edits are kept per page of this size.
pub const PAGE_BYTES: usize = 4096;
/// Largest section one read returns, and largest single change.
pub const MAX_WINDOW_BYTES: usize = 1 << 20;
/// Most changed bytes (counted in whole pages) one document keeps.
pub const MAX_OVERLAY_BYTES: usize = 16 << 20;
const MAX_OVERLAY_PAGES: usize = MAX_OVERLAY_BYTES / PAGE_BYTES;
/// Most bytes Undo remembers; older steps are forgotten first.
pub const MAX_HISTORY_BYTES: usize = 16 << 20;
/// Longest byte string a search looks for.
pub const MAX_PATTERN_BYTES: usize = 4096;
/// Most difference ranges a comparison lists (the counts stay exact).
pub const MAX_LISTED_RANGES: usize = 4096;
/// Bytes read per step of a scan (search, compare, copy, patch proof).
pub(super) const SCAN_BYTES: usize = 4 << 20;

/// Somewhere bytes are read from, a window at a time.
pub trait ByteSource: Send + Sync {
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fills `buffer` from `offset`. The caller keeps the range inside
    /// [`ByteSource::len`].
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<(), HexError>;

    /// Where the bytes come from, for display.
    fn path(&self) -> Option<&Path> {
        None
    }

    /// The open file's descriptor, for a helper program to read the same
    /// file through `/dev/fd` (never by path).
    fn fd(&self) -> Option<RawFd> {
        None
    }

    /// Refuses if the bytes behind this source have changed since it was
    /// opened.
    fn unchanged(&self) -> Result<(), HexError> {
        Ok(())
    }
}

/// A regular file, opened once and read in place.
pub struct FileSource {
    path: PathBuf,
    file: File,
    stamp: Stamp,
}

/// What must stay the same for the open file to still be the file opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            len: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

impl FileSource {
    /// Opens `path` under the shared [`crate::safe_read`] policy (absolute,
    /// no symbolic link unless inside `trusted`), read-only and any size.
    pub fn open(path: &Path, trusted: &TrustedRoots) -> Result<Self, HexError> {
        let file = open_bounded_read(path, trusted)
            .map_err(|refusal| open_refusal(path, refusal))?
            .into_file();
        let metadata = file.metadata().map_err(|error| io(path, error))?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            stamp: Stamp::of(&metadata),
        })
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> u64 {
        self.stamp.len
    }

    /// Refuses before reading if the file has changed, and refuses the
    /// bytes read if it changed while they were being read.
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<(), HexError> {
        self.unchanged()?;
        self.file
            .read_exact_at(buffer, offset)
            .map_err(|error| io(&self.path, error))?;
        #[cfg(test)]
        tests::after_read(&self.path);
        self.unchanged()
    }

    fn path(&self) -> Option<&Path> {
        Some(&self.path)
    }

    fn fd(&self) -> Option<RawFd> {
        Some(self.file.as_raw_fd())
    }

    fn unchanged(&self) -> Result<(), HexError> {
        let metadata = self
            .file
            .metadata()
            .map_err(|error| io(&self.path, error))?;
        if Stamp::of(&metadata) != self.stamp {
            return Err(HexError::Changed(self.path.clone()));
        }
        Ok(())
    }
}

/// Bytes already in memory (handed over by their owner).
pub struct BytesSource(pub Vec<u8>);

impl ByteSource for BytesSource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<(), HexError> {
        let start = usize::try_from(offset).map_err(|_| HexError::OutOfRange)?;
        let bytes = self
            .0
            .get(start..start + buffer.len())
            .ok_or(HexError::OutOfRange)?;
        buffer.copy_from_slice(bytes);
        Ok(())
    }
}

/// A copy being written under a private staging name beside its
/// destination, in a folder held open by descriptor. The destination name
/// is only ever created, by a rename that refuses to replace anything, and
/// never deleted: a failed or stopped copy removes only its staging name.
pub(super) struct Staged {
    directory: File,
    destination: PathBuf,
    name: CString,
    staging: CString,
    file: File,
}

fn exists_at(directory: &File, name: &CString) -> bool {
    // SAFETY: zeroed `stat` is a valid out-parameter for fstatat.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid descriptor, C string and out-parameter.
    unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        ) == 0
    }
}

#[cfg(test)]
thread_local! {
    /// Free space a test pretends the destination has, on this thread.
    pub(super) static PRETEND_FREE: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// Makes staging names unique within this process.
static STAGING_SERIAL: AtomicU64 = AtomicU64::new(0);

impl Staged {
    pub(super) fn create(path: &Path) -> Result<Self, HexError> {
        let not_a_name = || HexError::Io(format!("{}: not a file name", path.display()));
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(not_a_name());
        };
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let directory = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(parent)
            .map_err(|error| io(parent, error))?;
        let staged_name = |serial: u64| {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.subsec_nanos());
            let mut staging = b".".to_vec();
            staging.extend_from_slice(name.as_bytes());
            staging.extend_from_slice(
                format!(
                    ".emuwiz-partial-{}-{serial}-{nanos:08x}",
                    std::process::id()
                )
                .as_bytes(),
            );
            CString::new(staging)
        };
        let name = CString::new(name.as_bytes()).map_err(|_| not_a_name())?;
        // Refuse early, before a long write, when the name is taken; the
        // final rename refuses again if it is taken by then.
        if exists_at(&directory, &name) {
            return Err(HexError::DestinationExists(path.to_path_buf()));
        }
        for _ in 0..16 {
            let serial = STAGING_SERIAL.fetch_add(1, Ordering::Relaxed);
            let staging = staged_name(serial).map_err(|_| not_a_name())?;
            // SAFETY: valid directory descriptor and C string.
            let fd = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    staging.as_ptr(),
                    // Read too: a BPS target copy reads back what was
                    // written, and xdelta3 re-reads a staged patch.
                    libc::O_RDWR
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o600 as libc::c_uint,
                )
            };
            if fd >= 0 {
                return Ok(Self {
                    directory,
                    destination: path.to_path_buf(),
                    name,
                    staging,
                    // SAFETY: `fd` was just opened and is owned by nothing else.
                    file: unsafe { File::from_raw_fd(fd) },
                });
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(io(path, error));
            }
        }
        Err(HexError::Io(format!(
            "{}: no free staging name beside it",
            path.display()
        )))
    }

    /// Gives the finished copy its name, refusing to replace anything that
    /// is there by now. On any refusal the staging name is removed.
    pub(super) fn publish(self) -> Result<(), HexError> {
        #[cfg(test)]
        tests::before_publish(&self.destination);
        let (directory, staging, name) = (self.directory.as_raw_fd(), &self.staging, &self.name);
        // SAFETY: valid descriptor and C strings; RENAME_NOREPLACE makes
        // the kernel refuse (EEXIST) instead of replacing the destination.
        let renamed = unsafe {
            libc::renameat2(
                directory,
                staging.as_ptr(),
                directory,
                name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        let result = if renamed == 0 {
            Ok(())
        } else {
            let error = std::io::Error::last_os_error();
            match error.raw_os_error() {
                // A filesystem without RENAME_NOREPLACE: link the staging
                // file to the name (which also refuses an existing name),
                // then drop the staging name.
                Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => {
                    // SAFETY: valid descriptor and C strings.
                    if unsafe {
                        libc::linkat(directory, staging.as_ptr(), directory, name.as_ptr(), 0)
                    } == 0
                    {
                        Ok(())
                    } else {
                        Err(std::io::Error::last_os_error())
                    }
                }
                _ => Err(error),
            }
        };
        let result = result.map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                HexError::DestinationExists(self.destination.clone())
            } else {
                io(&self.destination, error)
            }
        });
        // After a rename the staging name is gone already; after a link or
        // a refusal it is ours to remove. Never the destination.
        self.discard();
        if result.is_ok() {
            let _ = self.directory.sync_all();
        }
        result
    }

    pub(super) fn file(&self) -> &File {
        &self.file
    }

    /// Refuses unless `need` bytes plus `margin` are free where the copy is
    /// written; returns the free bytes.
    pub(super) fn require_space(&self, need: u64, margin: u64) -> Result<u64, HexError> {
        // SAFETY: zeroed `statvfs` is a valid out-parameter for fstatvfs.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: valid descriptor and out-parameter.
        if unsafe { libc::fstatvfs(self.file.as_raw_fd(), &mut stat) } != 0 {
            return Err(io(&self.destination, std::io::Error::last_os_error()));
        }
        let free = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
        #[cfg(test)]
        let free = PRETEND_FREE.with(|pretend| pretend.get()).unwrap_or(free);
        let want = need.saturating_add(margin);
        if free < want {
            return Err(HexError::Unsupported(format!(
                "There is not enough free space beside {}: this needs {} MiB free (the result \
                 and {} MiB to spare) and {} MiB is free. Nothing was written",
                self.destination.display(),
                want.div_ceil(1 << 20),
                margin >> 20,
                free >> 20
            )));
        }
        Ok(free)
    }

    /// Makes the written bytes durable before the copy gets its name.
    pub(super) fn finish(&self) -> Result<(), HexError> {
        self.file
            .sync_all()
            .map_err(|error| io(&self.destination, error))
    }

    /// Removes the staging name only.
    pub(super) fn discard(&self) {
        // SAFETY: valid descriptor and C string.
        unsafe { libc::unlinkat(self.directory.as_raw_fd(), self.staging.as_ptr(), 0) };
    }
}

fn io(path: &Path, error: std::io::Error) -> HexError {
    HexError::Io(format!("{}: {error}", path.display()))
}

/// Progress of a long scan, shared with the thread that shows it; also how
/// that thread asks the scan to stop.
#[derive(Debug, Default)]
pub struct Progress {
    cancel: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// How far the current scan is, when it has started.
    pub fn fraction(&self) -> Option<f32> {
        let total = self.total.load(Ordering::Relaxed);
        (total > 0).then(|| self.done.load(Ordering::Relaxed) as f32 / total as f32)
    }

    pub(super) fn step(&self, done: u64, total: u64) -> Result<(), HexError> {
        self.total.store(total, Ordering::Relaxed);
        self.done.store(done, Ordering::Relaxed);
        if self.is_cancelled() {
            return Err(HexError::Cancelled);
        }
        Ok(())
    }
}

/// How two byte streams differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDiff {
    pub left_len: u64,
    pub right_len: u64,
    /// Differing bytes, counting every byte past the end of the shorter one.
    pub differing: u64,
    /// The first [`MAX_LISTED_RANGES`] runs of differing bytes.
    pub ranges: Vec<Range<u64>>,
    /// More runs exist than are listed.
    pub truncated: bool,
}

impl StreamDiff {
    fn new(left_len: u64, right_len: u64) -> Self {
        Self {
            left_len,
            right_len,
            differing: 0,
            ranges: Vec::new(),
            truncated: false,
        }
    }

    fn add(&mut self, range: Range<u64>) {
        if range.is_empty() {
            return;
        }
        self.differing += range.end - range.start;
        if let Some(last) = self.ranges.last_mut()
            && last.end == range.start
        {
            last.end = range.end;
        } else if self.ranges.len() == MAX_LISTED_RANGES {
            self.truncated = true;
        } else {
            self.ranges.push(range);
        }
    }
}

/// One undoable change: where, and the bytes it replaced.
struct Change {
    offset: u64,
    before: Vec<u8>,
}

/// Original pages read ahead for one change; see
/// [`SectionedDocument::originals`].
#[derive(Debug, Default)]
pub struct Originals(BTreeMap<u64, Box<[u8]>>);

impl Originals {
    fn page(&self, page: u64) -> Result<&[u8], HexError> {
        self.0.get(&page).map(|bytes| &bytes[..]).ok_or_else(|| {
            HexError::Io("the original bytes for this change were not read first".into())
        })
    }
}

/// A file of any size, read in sections, with an in-memory overlay of edits.
pub struct SectionedDocument {
    source: Box<dyn ByteSource>,
    note: Option<&'static str>,
    /// Page index -> the page as edited; only pages that differ are kept.
    pages: BTreeMap<u64, Box<[u8]>>,
    history: VecDeque<Change>,
    history_bytes: usize,
    history_trimmed: bool,
}

impl SectionedDocument {
    /// Opens `path` read-only, whatever its size.
    pub fn open(path: &Path, trusted: &TrustedRoots) -> Result<Self, HexError> {
        Self::from_source(Box::new(FileSource::open(path, trusted)?))
    }

    pub fn from_source(source: Box<dyn ByteSource>) -> Result<Self, HexError> {
        let mut head = vec![0; source.len().min(16) as usize];
        source.read_at(0, &mut head)?;
        Ok(Self {
            note: container_note(&head),
            source,
            pages: BTreeMap::new(),
            history: VecDeque::new(),
            history_bytes: 0,
            history_trimmed: false,
        })
    }

    pub fn source(&self) -> Option<&Path> {
        self.source.path()
    }

    pub(super) fn source_fd(&self) -> Option<RawFd> {
        self.source.fd()
    }

    pub(super) fn source_unchanged(&self) -> Result<(), HexError> {
        self.source.unchanged()
    }

    /// The edited view, for this module's siblings.
    pub(super) fn read_working(&self, offset: u64, buffer: &mut [u8]) -> Result<(), HexError> {
        self.fill_working(offset, buffer)
    }

    pub fn len(&self) -> u64 {
        self.source.len()
    }

    pub fn is_empty(&self) -> bool {
        self.source.is_empty()
    }

    /// A plain-words warning when the file is a compressed container, so its
    /// bytes are not the game's own.
    pub fn note(&self) -> Option<&'static str> {
        self.note
    }

    pub fn is_modified(&self) -> bool {
        !self.pages.is_empty()
    }

    /// Memory the edits hold, in bytes.
    pub fn overlay_bytes(&self) -> usize {
        self.pages.len() * PAGE_BYTES
    }

    /// Up to `length` bytes of the edited view from `offset`, fewer at the
    /// end of the file; refused past [`MAX_WINDOW_BYTES`].
    pub fn read(&self, offset: u64, length: usize) -> Result<Vec<u8>, HexError> {
        let mut buffer = self.window(offset, length)?;
        self.fill_working(offset, &mut buffer)?;
        Ok(buffer)
    }

    /// The same window of the original.
    pub fn read_original(&self, offset: u64, length: usize) -> Result<Vec<u8>, HexError> {
        let mut buffer = self.window(offset, length)?;
        self.source.read_at(offset, &mut buffer)?;
        Ok(buffer)
    }

    fn window(&self, offset: u64, length: usize) -> Result<Vec<u8>, HexError> {
        if length > MAX_WINDOW_BYTES {
            return Err(HexError::Unsupported(format!(
                "read at most {MAX_WINDOW_BYTES} bytes at a time"
            )));
        }
        if offset > self.len() {
            return Err(HexError::OutOfRange);
        }
        Ok(vec![0; (self.len() - offset).min(length as u64) as usize])
    }

    /// The edited view: the original with the overlay on top.
    fn fill_working(&self, offset: u64, buffer: &mut [u8]) -> Result<(), HexError> {
        if buffer.is_empty() {
            return Ok(());
        }
        self.source.read_at(offset, buffer)?;
        let end = offset + buffer.len() as u64;
        let first = offset / PAGE_BYTES as u64;
        let last = (end - 1) / PAGE_BYTES as u64;
        for (&page, bytes) in self.pages.range(first..=last) {
            let start = page * PAGE_BYTES as u64;
            let from = start.max(offset);
            let to = (start + bytes.len() as u64).min(end);
            buffer[(from - offset) as usize..(to - offset) as usize]
                .copy_from_slice(&bytes[(from - start) as usize..(to - start) as usize]);
        }
        Ok(())
    }

    /// The original pages under `length` bytes from `offset`, read ahead
    /// (on a worker) so that [`Self::set_bytes_with`] and
    /// [`Self::undo_with`] read nothing themselves.
    pub fn originals(&self, offset: u64, length: usize) -> Result<Originals, HexError> {
        if length > MAX_WINDOW_BYTES {
            return Err(HexError::TooManyEdits);
        }
        let end = offset
            .checked_add(length as u64)
            .filter(|end| *end <= self.len())
            .ok_or(HexError::OutOfRange)?;
        let mut pages = BTreeMap::new();
        if length > 0 {
            for page in offset / PAGE_BYTES as u64..=(end - 1) / PAGE_BYTES as u64 {
                pages.insert(page, self.original_page(page)?.into_boxed_slice());
            }
        }
        Ok(Originals(pages))
    }

    /// Where the change Undo would take back is, for [`Self::originals`].
    pub fn undo_span(&self) -> Option<(u64, usize)> {
        self.history
            .back()
            .map(|change| (change.offset, change.before.len()))
    }

    fn original_page(&self, page: u64) -> Result<Vec<u8>, HexError> {
        let start = page * PAGE_BYTES as u64;
        let mut bytes = vec![0; (self.len() - start).min(PAGE_BYTES as u64) as usize];
        self.source.read_at(start, &mut bytes)?;
        Ok(bytes)
    }

    /// Overwrites bytes in the edited view. The size never changes.
    pub fn set_bytes(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HexError> {
        let originals = self.originals(offset, bytes.len())?;
        self.set_bytes_with(offset, bytes, &originals)
    }

    /// [`Self::set_bytes`] with the original pages already read, so the
    /// file is not touched.
    pub fn set_bytes_with(
        &mut self,
        offset: u64,
        bytes: &[u8],
        originals: &Originals,
    ) -> Result<(), HexError> {
        if bytes.len() > MAX_WINDOW_BYTES {
            return Err(HexError::TooManyEdits);
        }
        let end = offset
            .checked_add(bytes.len() as u64)
            .ok_or(HexError::OutOfRange)?;
        if end > self.len() {
            return Err(HexError::OutOfRange);
        }
        let mut before = vec![0; bytes.len()];
        for (index, byte) in before.iter_mut().enumerate() {
            let at = offset + index as u64;
            let page = at / PAGE_BYTES as u64;
            let within = (at % PAGE_BYTES as u64) as usize;
            *byte = match self.pages.get(&page) {
                Some(edited) => edited[within],
                None => originals.page(page)?[within],
            };
        }
        if before == bytes {
            return Ok(());
        }
        self.write(offset, bytes, true, originals)?;
        self.history_bytes += before.len();
        self.history.push_back(Change { offset, before });
        while self.history_bytes > MAX_HISTORY_BYTES {
            let Some(oldest) = self.history.pop_front() else {
                break;
            };
            self.history_bytes -= oldest.before.len();
            self.history_trimmed = true;
        }
        Ok(())
    }

    /// Writes into the overlay. Every page is read before anything changes,
    /// so a failed read leaves the document as it was; a page that ends up
    /// equal to the original is dropped.
    fn write(
        &mut self,
        offset: u64,
        bytes: &[u8],
        bounded: bool,
        originals: &Originals,
    ) -> Result<(), HexError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let end = offset + bytes.len() as u64;
        let first = offset / PAGE_BYTES as u64;
        let last = (end - 1) / PAGE_BYTES as u64;
        let mut staged = Vec::new();
        for page in first..=last {
            let original = originals.page(page)?.to_vec();
            let mut edited = match self.pages.get(&page) {
                Some(current) => current.to_vec(),
                None => original.clone(),
            };
            let start = page * PAGE_BYTES as u64;
            let from = start.max(offset);
            let to = (start + edited.len() as u64).min(end);
            edited[(from - start) as usize..(to - start) as usize]
                .copy_from_slice(&bytes[(from - offset) as usize..(to - offset) as usize]);
            staged.push((page, (edited != original).then_some(edited)));
        }
        let added = staged
            .iter()
            .filter(|(page, edited)| edited.is_some() && !self.pages.contains_key(page))
            .count();
        let removed = staged
            .iter()
            .filter(|(page, edited)| edited.is_none() && self.pages.contains_key(page))
            .count();
        if bounded && self.pages.len() + added - removed > MAX_OVERLAY_PAGES {
            return Err(HexError::TooManyEdits);
        }
        for (page, edited) in staged {
            match edited {
                Some(edited) => self.pages.insert(page, edited.into_boxed_slice()),
                None => self.pages.remove(&page),
            };
        }
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }

    /// Whether the oldest changes can no longer be undone (Undo keeps
    /// [`MAX_HISTORY_BYTES`]).
    pub fn history_trimmed(&self) -> bool {
        self.history_trimmed
    }

    /// Takes back the most recent change; `false` when there is none.
    pub fn undo(&mut self) -> Result<bool, HexError> {
        let Some((offset, length)) = self.undo_span() else {
            return Ok(false);
        };
        let originals = self.originals(offset, length)?;
        self.undo_with(&originals)
    }

    /// [`Self::undo`] with the original pages already read (see
    /// [`Self::undo_span`]).
    pub fn undo_with(&mut self, originals: &Originals) -> Result<bool, HexError> {
        let Some(change) = self.history.pop_back() else {
            return Ok(false);
        };
        // The state before the change was within the overlay bound, so
        // restoring it cannot exceed it.
        if let Err(error) = self.write(change.offset, &change.before, false, originals) {
            self.history.push_back(change);
            return Err(error);
        }
        self.history_bytes -= change.before.len();
        Ok(true)
    }

    /// Back to the original, as one step that cannot itself be undone.
    pub fn revert_all(&mut self) {
        self.pages.clear();
        self.history.clear();
        self.history_bytes = 0;
        self.history_trimmed = false;
    }

    /// Calls `each` with every run of changed bytes, in order (runs that
    /// meet across a page boundary are joined).
    fn for_each_change(
        &self,
        mut each: impl FnMut(Range<u64>) -> Result<(), HexError>,
    ) -> Result<(), HexError> {
        let mut pending: Option<Range<u64>> = None;
        for (&page, edited) in &self.pages {
            let original = self.original_page(page)?;
            let start = page * PAGE_BYTES as u64;
            for range in diff::ranges(&original, edited) {
                let range = start + range.start as u64..start + range.end as u64;
                match pending.as_mut() {
                    Some(run) if run.end == range.start => run.end = range.end,
                    _ => {
                        if let Some(run) = pending.replace(range) {
                            each(run)?;
                        }
                    }
                }
            }
        }
        if let Some(run) = pending {
            each(run)?;
        }
        Ok(())
    }

    /// The changed bytes: their count and the first runs of them.
    pub fn changes(&self) -> Result<StreamDiff, HexError> {
        let mut summary = StreamDiff::new(self.len(), self.len());
        self.for_each_change(|run| {
            summary.add(run);
            Ok(())
        })?;
        Ok(summary)
    }

    /// The first place at or after `from` where the edited view holds
    /// `pattern`.
    pub fn find(
        &self,
        pattern: &[u8],
        from: u64,
        progress: &Progress,
    ) -> Result<Option<u64>, HexError> {
        if pattern.is_empty() || pattern.len() > MAX_PATTERN_BYTES {
            return Err(HexError::Unsupported(format!(
                "search for 1 to {MAX_PATTERN_BYTES} bytes"
            )));
        }
        let total = self.len();
        let width = pattern.len();
        let mut buffer = vec![0; SCAN_BYTES + width - 1];
        let mut at = from;
        while at < total {
            progress.step(at, total)?;
            let length = (total - at).min(buffer.len() as u64) as usize;
            if length < width {
                break;
            }
            let window = &mut buffer[..length];
            self.fill_working(at, window)?;
            if let Some(found) = position(window, pattern) {
                return Ok(Some(at + found as u64));
            }
            at += SCAN_BYTES as u64;
        }
        progress.step(total, total)?;
        Ok(None)
    }

    /// Compares the edited view with `other`, byte for byte.
    pub fn compare(
        &self,
        other: &dyn ByteSource,
        progress: &Progress,
    ) -> Result<StreamDiff, HexError> {
        let (left_len, right_len) = (self.len(), other.len());
        let common = left_len.min(right_len);
        let total = left_len.max(right_len);
        let mut summary = StreamDiff::new(left_len, right_len);
        let mut left = vec![0; SCAN_BYTES];
        let mut right = vec![0; SCAN_BYTES];
        let mut at = 0;
        while at < common {
            progress.step(at, total)?;
            let length = (common - at).min(SCAN_BYTES as u64) as usize;
            self.fill_working(at, &mut left[..length])?;
            other.read_at(at, &mut right[..length])?;
            for range in diff::ranges(&left[..length], &right[..length]) {
                summary.add(at + range.start as u64..at + range.end as u64);
            }
            at += length as u64;
        }
        summary.add(common..total);
        progress.step(total, total)?;
        Ok(summary)
    }

    /// CRC32, MD5, SHA-1 and SHA-256 of the edited view, or of the original
    /// when `original` is set, in one streamed pass.
    pub fn checksums(&self, original: bool, progress: &Progress) -> Result<Checksums, HexError> {
        let total = self.len();
        let mut summer = Summer::new();
        let mut buffer = vec![0; SCAN_BYTES];
        let mut at = 0;
        while at < total {
            progress.step(at, total)?;
            let length = (total - at).min(SCAN_BYTES as u64) as usize;
            let section = &mut buffer[..length];
            if original {
                self.source.read_at(at, section)?;
            } else {
                self.fill_working(at, section)?;
            }
            summer.update(section);
            at += length as u64;
        }
        progress.step(total, total)?;
        Ok(summer.finish())
    }

    /// Writes the edited view to a new file at `destination`, which must not
    /// exist. The copy is written under a staging name beside it and only
    /// then given its name; nothing is ever deleted at `destination`.
    pub fn save_copy(&self, destination: &Path, progress: &Progress) -> Result<(), HexError> {
        let mut staged = Staged::create(destination)?;
        let written = self.stream_into(&mut staged.file, destination, progress);
        let written = written.and_then(|()| {
            staged
                .file
                .sync_all()
                .map_err(|error| io(destination, error))
        });
        match written {
            Ok(()) => staged.publish(),
            Err(error) => {
                staged.discard();
                Err(error)
            }
        }
    }

    fn stream_into(
        &self,
        file: &mut File,
        destination: &Path,
        progress: &Progress,
    ) -> Result<(), HexError> {
        let total = self.len();
        let mut buffer = vec![0; SCAN_BYTES];
        let mut at = 0;
        while at < total {
            progress.step(at, total)?;
            let length = (total - at).min(SCAN_BYTES as u64) as usize;
            self.fill_working(at, &mut buffer[..length])?;
            file.write_all(&buffer[..length])
                .map_err(|error| io(destination, error))?;
            at += length as u64;
        }
        progress.step(total, total)
    }

    /// The edits as a patch against the original. Up to
    /// [`MAX_DOCUMENT_BYTES`] both views are built in memory and the patch is
    /// proved by EmuWiz's own applier; past it only BPS is offered, built
    /// from the overlay and proved in one streamed pass.
    pub fn patch(&self, kind: PatchKind, progress: &Progress) -> Result<Vec<u8>, HexError> {
        if !self.is_modified() {
            return Err(PatchExportError::NoChanges.into());
        }
        let total = self.len();
        if total <= MAX_DOCUMENT_BYTES {
            let mut original = vec![0; total as usize];
            self.source.read_at(0, &mut original)?;
            let mut edited = vec![0; total as usize];
            self.fill_working(0, &mut edited)?;
            progress.step(total, total)?;
            return Ok(patch_export::create(kind, &original, &edited)?);
        }
        match kind {
            PatchKind::Ips => {
                debug_assert!(total > IPS_LIMIT as u64);
                Err(PatchExportError::BeyondIpsRange.into())
            }
            PatchKind::Bps => self.streamed_bps(progress),
        }
    }

    /// Writes [`Self::patch`] to a new file at `destination`.
    pub fn export_patch(
        &self,
        kind: PatchKind,
        destination: &Path,
        progress: &Progress,
    ) -> Result<(), HexError> {
        let patch = self.patch(kind, progress)?;
        write_new_file(destination, &patch)?;
        Ok(())
    }

    /// A BPS patch built from the overlay without loading the file, then
    /// decoded again and checked against both views in one pass before its
    /// footer (the two file CRC-32s) is written.
    pub(super) fn streamed_bps(&self, progress: &Progress) -> Result<Vec<u8>, HexError> {
        let total = self.len();
        if total > MAX_DECLARED_OUTPUT_BYTES {
            return Err(HexError::Unsupported(format!(
                "BPS patches in EmuWiz cover files up to {} GiB; this file is larger. \
                 Save a copy instead.",
                MAX_DECLARED_OUTPUT_BYTES >> 30
            )));
        }
        let mut runs = Vec::new();
        self.for_each_change(|run| Ok(patch_export::push_run(&mut runs, run)?))?;
        let mut body = patch_export::bps_body(total, total, &runs, |run, out: &mut Vec<u8>| {
            let start = out.len();
            out.resize(start + (run.end - run.start) as usize, 0);
            self.fill_working(run.start, &mut out[start..])
        })?;
        let writes = decode_target_reads(&body, total).map_err(|why| {
            HexError::Patch(PatchExportError::VerificationFailed(why.to_string()))
        })?;
        let (source_crc, target_crc) = self.prove(&body, &writes, progress)?;
        patch_export::bps_footer(&mut body, source_crc, target_crc);
        if let Some(why) = standalone_patch::inspection_refusal(true, &body) {
            return Err(PatchExportError::VerificationFailed(why).into());
        }
        Ok(body)
    }

    /// Rebuilds the edited view from the original and the patch's written
    /// runs, section by section, and refuses any difference. Returns the
    /// CRC-32s of the original and the edited view.
    fn prove(
        &self,
        body: &[u8],
        writes: &[(Range<u64>, usize)],
        progress: &Progress,
    ) -> Result<(u32, u32), HexError> {
        let total = self.len();
        let (mut source_crc, mut target_crc) = (Crc32::new(), Crc32::new());
        let mut original = vec![0; SCAN_BYTES];
        let mut edited = vec![0; SCAN_BYTES];
        let mut next = 0;
        let mut at = 0;
        while at < total {
            progress.step(at, total)?;
            let length = (total - at).min(SCAN_BYTES as u64) as usize;
            let end = at + length as u64;
            let (original, edited) = (&mut original[..length], &mut edited[..length]);
            self.source.read_at(at, original)?;
            self.fill_working(at, edited)?;
            source_crc.update(original);
            target_crc.update(edited);
            // `original` becomes the decoded view of this section.
            while next < writes.len() && writes[next].0.start < end {
                let (run, payload) = &writes[next];
                let from = run.start.max(at);
                let to = run.end.min(end);
                let skip = (from - run.start) as usize;
                original[(from - at) as usize..(to - at) as usize]
                    .copy_from_slice(&body[payload + skip..payload + skip + (to - from) as usize]);
                if run.end > end {
                    break;
                }
                next += 1;
            }
            if original != edited {
                return Err(PatchExportError::VerificationFailed(
                    "decoding it did not give back the edited file".into(),
                )
                .into());
            }
            at = end;
        }
        progress.step(total, total)?;
        Ok((source_crc.finish(), target_crc.finish()))
    }
}

/// The written runs of a footerless BPS body (output range, payload start),
/// checking that it describes a same-size file with only source and target
/// reads, as the workshop writes it.
fn decode_target_reads(body: &[u8], total: u64) -> Result<Vec<(Range<u64>, usize)>, &'static str> {
    let mut at = 4;
    let source = read_var(body, &mut at)?;
    let target = read_var(body, &mut at)?;
    let metadata = read_var(body, &mut at)?;
    if body.get(..4) != Some(b"BPS1") || source != total || target != total || metadata != 0 {
        return Err("unexpected BPS header");
    }
    let mut writes = Vec::new();
    let mut output = 0u64;
    while at < body.len() {
        let action = read_var(body, &mut at)?;
        let length = (action >> 2) + 1;
        let end = output.checked_add(length).ok_or("length overflow")?;
        match action & 3 {
            BPS_SOURCE_READ => {}
            BPS_TARGET_READ => {
                let payload_end = at
                    .checked_add(usize::try_from(length).map_err(|_| "length overflow")?)
                    .ok_or("length overflow")?;
                if payload_end > body.len() {
                    return Err("truncated target read");
                }
                writes.push((output..end, at));
                at = payload_end;
            }
            _ => return Err("unexpected BPS action"),
        }
        output = end;
    }
    if output != total {
        return Err("the actions do not cover the file");
    }
    Ok(writes)
}

fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    let last_start = haystack.len().checked_sub(needle.len())?;
    let mut at = 0;
    while at <= last_start {
        at += haystack[at..=last_start].iter().position(|&b| b == first)?;
        if haystack[at + 1..at + needle.len()] == *rest {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// A warning for files whose bytes are a compressed container rather than
/// the game's own data. The file still opens; this says what is shown.
pub fn container_note(head: &[u8]) -> Option<&'static str> {
    const COMPRESSED: &str = "These are the compressed bytes of the container, not the \
         game's data: change them only if you are working on the container itself.";
    let notes: [(&[u8], &str); 12] = [
        (
            b"MComprHD",
            "This is a CHD (compressed disc image). The decompressed disc is not shown here \
             yet; these are the CHD's own compressed bytes, and editing them would corrupt it.",
        ),
        (
            b"PK\x03\x04",
            "This is a ZIP archive. Extract the game file and open that copy.",
        ),
        (
            b"7z\xBC\xAF\x27\x1C",
            "This is a 7-Zip archive. Extract the game file and open that copy.",
        ),
        (
            b"Rar!\x1A\x07",
            "This is a RAR archive. Extract the game file and open that copy.",
        ),
        (b"\x1F\x8B", COMPRESSED),
        (b"\xFD7zXZ\x00", COMPRESSED),
        (b"\x28\xB5\x2F\xFD", COMPRESSED),
        (
            b"#RZIPv",
            "This is a compressed RetroArch save state; its bytes are not the state itself.",
        ),
        (
            b"CISO",
            "This is a CSO (compressed ISO). Convert it to ISO to edit the disc.",
        ),
        (
            b"ZISO",
            "This is a ZSO (compressed ISO). Convert it to ISO to edit the disc.",
        ),
        (
            b"RVZ\x01",
            "This is an RVZ (compressed disc image). Convert it to ISO to edit the disc.",
        ),
        (
            b"WIA\x01",
            "This is a WIA (compressed disc image). Convert it to ISO to edit the disc.",
        ),
    ];
    notes
        .iter()
        .find(|(magic, _)| head.starts_with(magic))
        .map(|(_, note)| *note)
}

#[cfg(test)]
#[path = "sectioned_tests.rs"]
mod tests;
