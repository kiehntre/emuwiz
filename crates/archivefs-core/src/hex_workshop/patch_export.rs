//! Creating IPS and BPS patches from an original and an edited copy.
//!
//! A patch is built in memory from two byte buffers; nothing here reads or
//! writes a file. Every patch is decoded again by EmuWiz's own hardened
//! applier ([`crate::standalone_patch`]) and is returned only if it
//! reproduces the edited bytes exactly, so an export can never describe a
//! different result from the one the person made.
//!
//! The encoders are original code written from the public descriptions of
//! the formats: IPS ("PATCH", 24-bit offset records, "EOF", optional 24-bit
//! truncation size) and BPS (beat patch format 1: variable-length integers,
//! SourceRead/TargetRead actions, CRC-32 footer).

use crate::identity_source::hashing::Crc32;
use crate::save_editor::diff;
use crate::standalone_patch::{self, MAX_APPLY_BYTES, MAX_PATCH_BYTES};
use std::ops::Range;

/// A patch format the workshop can create.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchKind {
    Ips,
    Bps,
}

impl PatchKind {
    /// File extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Ips => "ips",
            Self::Bps => "bps",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchExportError {
    /// The edited copy is identical to the original.
    NoChanges,
    /// One side, or the patch itself, is larger than EmuWiz will apply.
    TooLarge,
    /// IPS addresses only the first 16 MiB; use BPS.
    BeyondIpsRange,
    /// The patch did not reproduce the edited copy when applied again.
    VerificationFailed(String),
}

impl std::fmt::Display for PatchExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoChanges => f.write_str("there are no changes to put in a patch"),
            Self::TooLarge => f.write_str("the file is too large to make a patch from"),
            Self::BeyondIpsRange => f.write_str(
                "IPS patches cannot describe files of 16 MiB or more; choose BPS instead",
            ),
            Self::VerificationFailed(why) => {
                write!(
                    f,
                    "the patch was not kept because checking it failed: {why}"
                )
            }
        }
    }
}

impl std::error::Error for PatchExportError {}

/// Builds a patch that turns `original` into `edited`, and proves it by
/// applying it to `original` with EmuWiz's own applier.
pub fn create(
    kind: PatchKind,
    original: &[u8],
    edited: &[u8],
) -> Result<Vec<u8>, PatchExportError> {
    if original == edited {
        return Err(PatchExportError::NoChanges);
    }
    if original.len() as u64 > MAX_APPLY_BYTES || edited.len() as u64 > MAX_APPLY_BYTES {
        return Err(PatchExportError::TooLarge);
    }
    let patch = match kind {
        PatchKind::Ips => encode_ips(original, edited)?,
        PatchKind::Bps => encode_bps(original, edited),
    };
    if patch.len() > MAX_PATCH_BYTES {
        return Err(PatchExportError::TooLarge);
    }
    let decoded = match kind {
        PatchKind::Ips => standalone_patch::apply_ips(original, &patch),
        PatchKind::Bps => standalone_patch::apply_bps(original, &patch),
    }
    .map_err(|error| PatchExportError::VerificationFailed(error.to_string()))?;
    if decoded != edited {
        return Err(PatchExportError::VerificationFailed(
            "applying it did not give back the edited copy".into(),
        ));
    }
    Ok(patch)
}

/// One past the largest offset (and output size) IPS can express.
const IPS_LIMIT: usize = 1 << 24;
/// A record starting here would read as the "EOF" marker.
const IPS_EOF_OFFSET: usize = 0x45_4F46;
const IPS_MAX_RECORD: usize = 0xFFFF;

/// The byte ranges of `edited` that must be written: every byte that
/// differs from `original` or lies past its end. Bytes past the end of a
/// shorter `edited` are not written; the size says where it stops.
fn changed(original: &[u8], edited: &[u8]) -> Vec<Range<usize>> {
    diff::ranges(original, edited)
        .into_iter()
        .map(|range| range.start..range.end.min(edited.len()))
        .filter(|range| !range.is_empty())
        .collect()
}

fn encode_ips(original: &[u8], edited: &[u8]) -> Result<Vec<u8>, PatchExportError> {
    if edited.len() >= IPS_LIMIT {
        return Err(PatchExportError::BeyondIpsRange);
    }
    let mut patch = b"PATCH".to_vec();
    for range in changed(original, edited) {
        let mut at = range.start;
        while at < range.end {
            // Start one byte early rather than at the offset that spells
            // "EOF"; that byte already holds its edited value.
            let start = if at == IPS_EOF_OFFSET { at - 1 } else { at };
            let end = range.end.min(start + IPS_MAX_RECORD);
            let size = (end - start) as u16;
            patch.extend_from_slice(&(start as u32).to_be_bytes()[1..]);
            patch.extend_from_slice(&size.to_be_bytes());
            patch.extend_from_slice(&edited[start..end]);
            at = end;
        }
    }
    patch.extend_from_slice(b"EOF");
    if edited.len() < original.len() {
        patch.extend_from_slice(&(edited.len() as u32).to_be_bytes()[1..]);
    }
    Ok(patch)
}

const BPS_SOURCE_READ: u64 = 0;
const BPS_TARGET_READ: u64 = 1;

fn encode_bps(original: &[u8], edited: &[u8]) -> Vec<u8> {
    let mut patch = b"BPS1".to_vec();
    write_var(&mut patch, original.len() as u64);
    write_var(&mut patch, edited.len() as u64);
    write_var(&mut patch, 0);
    let same = |at: usize| original.get(at) == edited.get(at);
    let mut at = 0;
    while at < edited.len() {
        let start = at;
        let matching = same(at);
        while at < edited.len() && same(at) == matching {
            at += 1;
        }
        let mode = if matching {
            BPS_SOURCE_READ
        } else {
            BPS_TARGET_READ
        };
        write_var(&mut patch, (((at - start) as u64 - 1) << 2) | mode);
        if !matching {
            patch.extend_from_slice(&edited[start..at]);
        }
    }
    patch.extend_from_slice(&crc32(original).to_le_bytes());
    patch.extend_from_slice(&crc32(edited).to_le_bytes());
    let own = crc32(&patch);
    patch.extend_from_slice(&own.to_le_bytes());
    patch
}

/// BPS variable-length integer: seven bits per byte, low first, the last
/// byte flagged with the top bit, each continuation offset by one.
fn write_var(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let low = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(0x80 | low);
            return;
        }
        out.push(low);
        value -= 1;
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}

#[cfg(test)]
#[path = "patch_export_tests.rs"]
mod tests;
