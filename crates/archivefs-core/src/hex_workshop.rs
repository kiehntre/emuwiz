//! Hex Workshop (Project HEXDEX): byte-level work on copies of ROMs, saves
//! and snapshots.
//!
//! The workshop builds on what already exists rather than replacing it: the
//! save editor's byte comparison ([`crate::save_editor::diff`]), the hardened
//! patch appliers in [`crate::standalone_patch`] and the shared CRC-32.
//! Originals are never written here. Work happens on in-memory copies (or,
//! for large files, an overlay of edits over a file read in sections), and
//! what leaves the workshop is either a new file or a patch.

pub mod checksums;
pub mod document;
pub mod input;
pub mod large_patch;
pub mod patch_export;
pub mod sectioned;
pub mod summary;
