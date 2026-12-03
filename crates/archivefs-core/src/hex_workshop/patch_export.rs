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
use crate::standalone_patch::{self, MAX_APPLY_BYTES, MAX_PATCH_BYTES, MAX_RECORDS};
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
    /// The changes are scattered over more separate places than a patch
    /// EmuWiz accepts may hold.
    TooManyChanges,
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
            Self::TooManyChanges => f.write_str(
                "the copy differs in too many separate places for one patch; save a copy instead",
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
        PatchKind::Bps => encode_bps(original, edited)?,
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
    // The appliers do not enforce every inspection limit (the record count,
    // for one); a patch EmuWiz cannot inspect again is not kept.
    if let Some(why) = standalone_patch::inspection_refusal(kind == PatchKind::Bps, &patch) {
        return Err(PatchExportError::VerificationFailed(why));
    }
    Ok(patch)
}

/// One past the largest offset (and output size) IPS can express.
pub(super) const IPS_LIMIT: usize = 1 << 24;
/// A record starting here would read as the "EOF" marker.
const IPS_EOF_OFFSET: usize = 0x45_4F46;
const IPS_MAX_RECORD: usize = 0xFFFF;

/// Unchanged bytes shorter than this between two changes are written again
/// rather than skipped: an IPS record header alone is five bytes, and it
/// keeps finely scattered changes within the record limit.
const COALESCE_GAP: usize = 8;

/// The byte ranges of `edited` that must be written: every byte that
/// differs from `original` or lies past its end, with short unchanged gaps
/// between them included. Bytes past the end of a shorter `edited` are not
/// written; the size says where it stops. Refused when there would be more
/// ranges than an inspectable patch may hold.
fn changed(original: &[u8], edited: &[u8]) -> Result<Vec<Range<usize>>, PatchExportError> {
    let mut runs: Vec<Range<u64>> = Vec::new();
    for range in diff::ranges(original, edited) {
        let range = range.start..range.end.min(edited.len());
        push_run(&mut runs, range.start as u64..range.end as u64)?;
    }
    Ok(runs
        .into_iter()
        .map(|run| run.start as usize..run.end as usize)
        .collect())
}

/// Adds the next changed range (in ascending order) to `runs`, joining it to
/// the previous run across an unchanged gap shorter than [`COALESCE_GAP`].
/// Refused when there would be more runs than an inspectable patch may hold.
pub(super) fn push_run(
    runs: &mut Vec<Range<u64>>,
    range: Range<u64>,
) -> Result<(), PatchExportError> {
    if range.is_empty() {
        return Ok(());
    }
    match runs.last_mut() {
        Some(last) if range.start - last.end < COALESCE_GAP as u64 => last.end = range.end,
        _ => {
            if runs.len() == MAX_RECORDS {
                return Err(PatchExportError::TooManyChanges);
            }
            runs.push(range);
        }
    }
    Ok(())
}

fn encode_ips(original: &[u8], edited: &[u8]) -> Result<Vec<u8>, PatchExportError> {
    if edited.len() >= IPS_LIMIT {
        return Err(PatchExportError::BeyondIpsRange);
    }
    let mut patch = b"PATCH".to_vec();
    let mut records = 0usize;
    for range in changed(original, edited)? {
        let mut at = range.start;
        while at < range.end {
            // Start one byte early rather than at the offset that spells
            // "EOF"; that byte already holds its edited value.
            let start = if at == IPS_EOF_OFFSET { at - 1 } else { at };
            let end = range.end.min(start + IPS_MAX_RECORD);
            records += 1;
            if records > MAX_RECORDS {
                return Err(PatchExportError::TooManyChanges);
            }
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

pub(super) const BPS_SOURCE_READ: u64 = 0;
pub(super) const BPS_TARGET_READ: u64 = 1;

fn encode_bps(original: &[u8], edited: &[u8]) -> Result<Vec<u8>, PatchExportError> {
    let runs: Vec<Range<u64>> = changed(original, edited)?
        .into_iter()
        .map(|run| run.start as u64..run.end as u64)
        .collect();
    let mut patch = bps_body(
        original.len() as u64,
        edited.len() as u64,
        &runs,
        |run, out: &mut Vec<u8>| {
            out.extend_from_slice(&edited[run.start as usize..run.end as usize]);
            Ok::<(), PatchExportError>(())
        },
    )?;
    bps_footer(&mut patch, crc32(original), crc32(edited));
    Ok(patch)
}

/// A BPS patch up to its footer: the header, then each of `runs` written
/// from the target (its bytes come from `target`) and every gap read from
/// the source. Everything outside `runs` must be unchanged and inside the
/// source; [`bps_footer`] completes it.
pub(super) fn bps_body<E: From<PatchExportError>>(
    source_len: u64,
    target_len: u64,
    runs: &[Range<u64>],
    mut target: impl FnMut(Range<u64>, &mut Vec<u8>) -> Result<(), E>,
) -> Result<Vec<u8>, E> {
    let mut patch = b"BPS1".to_vec();
    write_var(&mut patch, source_len);
    write_var(&mut patch, target_len);
    write_var(&mut patch, 0);
    let mut actions = 0usize;
    let mut action = |patch: &mut Vec<u8>, length: u64, mode: u64| {
        actions += 1;
        write_var(patch, ((length - 1) << 2) | mode);
    };
    let mut at = 0;
    for run in runs {
        if run.start > at {
            action(&mut patch, run.start - at, BPS_SOURCE_READ);
        }
        action(&mut patch, run.end - run.start, BPS_TARGET_READ);
        target(run.clone(), &mut patch)?;
        if patch.len() > MAX_PATCH_BYTES {
            return Err(PatchExportError::TooLarge.into());
        }
        at = run.end;
    }
    if at < target_len {
        action(&mut patch, target_len - at, BPS_SOURCE_READ);
    }
    if actions > MAX_RECORDS {
        return Err(PatchExportError::TooManyChanges.into());
    }
    Ok(patch)
}

/// Appends the source, target and patch CRC-32s that end a BPS patch.
pub(super) fn bps_footer(patch: &mut Vec<u8>, source_crc: u32, target_crc: u32) {
    patch.extend_from_slice(&source_crc.to_le_bytes());
    patch.extend_from_slice(&target_crc.to_le_bytes());
    let own = crc32(patch);
    patch.extend_from_slice(&own.to_le_bytes());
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
