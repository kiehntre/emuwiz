//! A hex document: a read-only original and an in-memory working copy.
//!
//! Any regular file can be opened, up to [`MAX_DOCUMENT_BYTES`]. The file is
//! read once through the shared safe-read policy and is never written again:
//! edits change only the working copy, and what leaves the document is a new
//! file (a copy or a patch) created where nothing exists yet. Replacing a
//! live save stays with the save editor and the guarded single-file restore,
//! which own the backup, the journal and Undo.

use super::patch_export::{self, PatchExportError, PatchKind};
use crate::memory_card_manager::{CardError, sha256_hex, write_new_file};
use crate::safe_read::{SafeReadRefusal, TrustedRoots, open_bounded_read};
use crate::save_editor::diff;
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Largest file the workshop opens: 8 MiB memory cards and most save
/// states fit; whole disc images do not.
pub const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HexError {
    Io(String),
    /// Not a regular file (a folder, device, pipe or symbolic link).
    NotAFile(PathBuf),
    TooLarge(u64),
    /// The edit reaches past the end of the file.
    OutOfRange,
    /// Something already exists where a copy or patch was to be created.
    DestinationExists(PathBuf),
    Patch(PatchExportError),
    /// The original changed on disk while it was open (large files are read
    /// in sections, so a change would mix old and new bytes).
    Changed(PathBuf),
    /// More changed bytes than the workshop keeps for one large file.
    TooManyEdits,
    /// Stopped at the user's request; nothing was kept.
    Cancelled,
    /// Something the workshop does not do, with the reason in plain words.
    Unsupported(String),
}

impl std::fmt::Display for HexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(why) => f.write_str(why),
            Self::NotAFile(path) => write!(f, "{} is not an ordinary file", path.display()),
            Self::TooLarge(size) => write!(
                f,
                "the file is {size} bytes; the Hex Workshop opens files up to {MAX_DOCUMENT_BYTES} bytes"
            ),
            Self::OutOfRange => f.write_str("the change reaches past the end of the file"),
            Self::DestinationExists(path) => write!(
                f,
                "{} already exists; choose a new name, nothing was replaced",
                path.display()
            ),
            Self::Patch(error) => write!(f, "{error}"),
            Self::Changed(path) => write!(
                f,
                "{} changed on disk while it was open; open it again to see the new bytes",
                path.display()
            ),
            Self::TooManyEdits => f.write_str(
                "too many changes for one large file: the Hex Workshop keeps up to 16 MiB of \
                 changed bytes and 1 MiB per change; save a copy and continue on that",
            ),
            Self::Cancelled => f.write_str("stopped; nothing was kept"),
            Self::Unsupported(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for HexError {}

impl From<PatchExportError> for HexError {
    fn from(error: PatchExportError) -> Self {
        Self::Patch(error)
    }
}

impl From<CardError> for HexError {
    fn from(error: CardError) -> Self {
        match error {
            CardError::DestinationExists(path) => Self::DestinationExists(path),
            other => Self::Io(other.to_string()),
        }
    }
}

/// One undoable change: where, and the bytes it replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    offset: usize,
    before: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct HexDocument {
    /// Where the original came from, for display; `None` for bytes that
    /// were handed over (a snapshot artifact, a memory read).
    source: Option<PathBuf>,
    original_sha256: String,
    original: Vec<u8>,
    working: Vec<u8>,
    history: Vec<Change>,
}

impl HexDocument {
    /// Reads `path` once, bounded, under the shared [`crate::safe_read`]
    /// policy: an absolute path with no symbolic link in it, unless the link
    /// and its target both lie inside `trusted` (a symlinked library).
    pub fn open(path: &Path, trusted: &TrustedRoots) -> Result<Self, HexError> {
        let bytes = read_original(path, trusted)?;
        let mut document = Self::from_bytes(bytes);
        document.source = Some(path.to_path_buf());
        Ok(document)
    }

    /// A document over bytes obtained elsewhere (already verified by their
    /// owner, for example a snapshot artifact).
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self {
            source: None,
            original_sha256: sha256_hex(&bytes),
            working: bytes.clone(),
            original: bytes,
            history: Vec::new(),
        }
    }

    pub fn source(&self) -> Option<&Path> {
        self.source.as_deref()
    }

    pub fn original_sha256(&self) -> &str {
        &self.original_sha256
    }

    pub fn original(&self) -> &[u8] {
        &self.original
    }

    pub fn working(&self) -> &[u8] {
        &self.working
    }

    pub fn len(&self) -> usize {
        self.working.len()
    }

    pub fn is_empty(&self) -> bool {
        self.working.is_empty()
    }

    pub fn is_modified(&self) -> bool {
        self.working != self.original
    }

    /// Runs of bytes that differ from the original.
    pub fn changed_ranges(&self) -> Vec<Range<usize>> {
        diff::ranges(&self.original, &self.working)
    }

    /// Overwrites bytes in the working copy. The size never changes.
    pub fn set_bytes(&mut self, offset: usize, bytes: &[u8]) -> Result<(), HexError> {
        let end = offset
            .checked_add(bytes.len())
            .ok_or(HexError::OutOfRange)?;
        let target = self
            .working
            .get_mut(offset..end)
            .ok_or(HexError::OutOfRange)?;
        if target == bytes {
            return Ok(());
        }
        self.history.push(Change {
            offset,
            before: target.to_vec(),
        });
        target.copy_from_slice(bytes);
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }

    /// Takes back the most recent change; `false` when there is none.
    pub fn undo(&mut self) -> bool {
        let Some(change) = self.history.pop() else {
            return false;
        };
        let end = change.offset + change.before.len();
        self.working[change.offset..end].copy_from_slice(&change.before);
        true
    }

    /// Back to the original, as one step that cannot itself be undone.
    pub fn revert_all(&mut self) {
        self.working.clone_from(&self.original);
        self.history.clear();
    }

    /// The working copy as a patch against the original.
    pub fn patch(&self, kind: PatchKind) -> Result<Vec<u8>, HexError> {
        patch_export::create(kind, &self.original, &self.working).map_err(HexError::Patch)
    }

    /// Writes the patch to a new file at `destination`.
    pub fn export_patch(&self, kind: PatchKind, destination: &Path) -> Result<(), HexError> {
        let patch = self.patch(kind)?;
        write_new_file(destination, &patch)?;
        Ok(())
    }

    /// Writes the working copy to a new file at `destination`. An existing
    /// file, the original included, is never replaced.
    pub fn save_copy(&self, destination: &Path) -> Result<(), HexError> {
        write_new_file(destination, &self.working)?;
        Ok(())
    }
}

fn read_original(path: &Path, trusted: &TrustedRoots) -> Result<Vec<u8>, HexError> {
    let file = open_bounded_read(path, trusted).map_err(|refusal| open_refusal(path, refusal))?;
    if file.len() > MAX_DOCUMENT_BYTES {
        return Err(HexError::TooLarge(file.len()));
    }
    let mut bytes = Vec::new();
    file.into_file()
        .take(MAX_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| HexError::Io(format!("{}: {error}", path.display())))?;
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(HexError::TooLarge(bytes.len() as u64));
    }
    Ok(bytes)
}

/// What a safe-read refusal means to someone opening a file in the workshop.
pub(super) fn open_refusal(path: &Path, refusal: SafeReadRefusal) -> HexError {
    match refusal {
        SafeReadRefusal::NotRegularFile
        | SafeReadRefusal::SymlinkInPath(_)
        | SafeReadRefusal::NoTrustedRoots
        | SafeReadRefusal::SymlinkOutsideTrustedRoots
        | SafeReadRefusal::TargetOutsideTrustedRoots => HexError::NotAFile(path.to_path_buf()),
        other => HexError::Io(format!("{}: {}", path.display(), other.detail())),
    }
}

#[cfg(test)]
#[path = "document_tests.rs"]
mod tests;
