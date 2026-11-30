//! Whether a zip holds one ordinary file and nothing else.
//!
//! The preflight proves that a zip can be read safely. Calling its contents a
//! copy of one loose file needs more: that the zip has no room for anything the
//! comparison does not see. So there must be exactly one entry of any kind, not
//! even an empty folder, running from the first byte to the central directory.
//! Header fields that can carry other data are limited to one each of the usual
//! size, time and owner stamps: a few hundred bytes at the very most.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::dat::archive::zip_preflight::{ZipPreflightEntry, ZipPreflightInfo};

/// What a tail can hold after the central directory: ZIP64 record and locator,
/// the end record and the longest comment.
const MAX_TAIL_BYTES: u64 = 56 + 20 + 22 + u16::MAX as u64;
/// Extra fields that only repeat sizes or record times and owners, each with
/// the most bytes it has a use for: ZIP64, NTFS, and the Info-ZIP time and
/// owner stamps.
const PLAIN_EXTRA_FIELDS: &[(u16, usize)] = &[
    (0x0001, 28),
    (0x000a, 32),
    (0x5455, 13),
    (0x5855, 12),
    (0x7855, 4),
    (0x7875, 24),
];
const SIZES_FOLLOW_DATA: u16 = 1 << 3;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum LayoutProblem {
    /// Not exactly one ordinary file, or bytes that nothing accounts for.
    NotOneFile(String),
    Unreadable(String),
}

fn not_one_file<T>(reason: impl Into<String>) -> Result<T, LayoutProblem> {
    Err(LayoutProblem::NotOneFile(reason.into()))
}

/// Checks the whole container. Reads headers only, never packed data.
pub(super) fn require_one_ordinary_file(
    file: &mut File,
    info: &ZipPreflightInfo,
) -> Result<(), LayoutProblem> {
    let [member] = info.entries.as_slice() else {
        return not_one_file("the zip does not hold exactly one entry");
    };
    if member.is_directory
        || !matches!(unix_type(member), 0 | 0x8000)
        || member.external_attributes & 0x18 != 0
    {
        return not_one_file("the only member is not an ordinary file");
    }
    check_central_directory(file, info, member)?;
    check_member_fills_the_zip(file, info, member)?;
    check_tail(file, info)
}

fn unix_type(entry: &ZipPreflightEntry) -> u32 {
    (entry.external_attributes >> 16) & 0xf000
}

/// No entry comments, and no extra field that could hold other data or give the
/// member a second name.
fn check_central_directory(
    file: &mut File,
    info: &ZipPreflightInfo,
    member: &ZipPreflightEntry,
) -> Result<(), LayoutProblem> {
    let central = read_at(
        file,
        info.central_directory_offset,
        info.central_directory_size,
    )?;
    let Some(fixed) = central.get(..46) else {
        return unreadable("the central directory ended early");
    };
    if u16_at(fixed, 32) != 0 {
        return not_one_file("a zip entry carries a comment");
    }
    if usize::from(u16_at(fixed, 28)) != member.name_raw.len() {
        return unreadable("the central directory changed while it was read");
    }
    let Some(extra) = central.get(46 + member.name_raw.len()..) else {
        return unreadable("the central directory ended early");
    };
    check_extra(extra)
}

/// Each known field at most once: repeats would be room for anything.
fn check_extra(mut extra: &[u8]) -> Result<(), LayoutProblem> {
    let mut seen = Vec::new();
    while !extra.is_empty() {
        let Some(header) = extra.get(..4) else {
            return not_one_file("a zip entry carries an incomplete extra field");
        };
        let size = usize::from(u16_at(header, 2));
        let id = u16_at(header, 0);
        let plain = PLAIN_EXTRA_FIELDS
            .iter()
            .any(|(known, most)| *known == id && size <= *most);
        if !plain || seen.contains(&id) {
            return not_one_file("a zip entry carries an extra field that is not understood");
        }
        seen.push(id);
        let Some(rest) = extra.get(4 + size..) else {
            return not_one_file("a zip entry carries an incomplete extra field");
        };
        extra = rest;
    }
    Ok(())
}

/// Every byte from the first to the central directory belongs to the one listed
/// entry: no prefix, no gap and no entry left off the list.
fn check_member_fills_the_zip(
    file: &mut File,
    info: &ZipPreflightInfo,
    member: &ZipPreflightEntry,
) -> Result<(), LayoutProblem> {
    if member.local_header_offset != 0 {
        return not_one_file("the zip holds bytes that belong to no listed entry");
    }
    check_local_header(file, member)?;
    let Some(gap) = info.central_directory_offset.checked_sub(member.data_end) else {
        return unreadable("the member overlaps the central directory");
    };
    if gap != 0 || member.flags & SIZES_FOLLOW_DATA != 0 {
        check_descriptor(file, member, gap)?;
    }
    Ok(())
}

/// The preflight compares a local header with the listing only when the sizes
/// are in it. When they follow the data the header must not claim others.
fn check_local_header(file: &mut File, entry: &ZipPreflightEntry) -> Result<(), LayoutProblem> {
    let header = read_at(
        file,
        entry.local_header_offset,
        entry.data_start - entry.local_header_offset,
    )?;
    if header.len() < 30 + entry.name_raw.len() {
        return unreadable("a local header ended early");
    }
    if entry.flags & SIZES_FOLLOW_DATA != 0 {
        let agrees = |at: usize, value: u64| {
            let claimed = u64::from(u32_at(&header, at));
            claimed == 0 || claimed == value || claimed == u64::from(u32::MAX)
        };
        if !agrees(14, u64::from(entry.crc32))
            || !agrees(18, entry.compressed_size)
            || !agrees(22, entry.logical_size)
        {
            return not_one_file("a local header disagrees with the zip's own listing");
        }
    }
    check_extra(&header[30 + entry.name_raw.len()..])
}

/// The bytes after an entry's data are exactly its data descriptor, and it
/// repeats what the listing says.
fn check_descriptor(
    file: &mut File,
    entry: &ZipPreflightEntry,
    gap: u64,
) -> Result<(), LayoutProblem> {
    if entry.flags & SIZES_FOLLOW_DATA == 0 || !matches!(gap, 12 | 16 | 20 | 24) {
        return not_one_file("the zip holds bytes that belong to no listed entry");
    }
    let bytes = read_at(file, entry.data_end, gap)?;
    let body = if matches!(gap, 16 | 24) {
        if &bytes[..4] != b"PK\x07\x08" {
            return not_one_file("the zip holds bytes that belong to no listed entry");
        }
        &bytes[4..]
    } else {
        &bytes[..]
    };
    let (compressed, logical) = if body.len() == 12 {
        (u64::from(u32_at(body, 4)), u64::from(u32_at(body, 8)))
    } else {
        (u64_at(body, 4), u64_at(body, 12))
    };
    if u32_at(body, 0) != entry.crc32
        || compressed != entry.compressed_size
        || logical != entry.logical_size
    {
        return not_one_file("an entry's trailing sizes disagree with the zip's own listing");
    }
    Ok(())
}

/// After the central directory: the end records, and no comment other than the
/// TorrentZip stamp.
fn check_tail(file: &mut File, info: &ZipPreflightInfo) -> Result<(), LayoutProblem> {
    let length = file
        .metadata()
        .map_err(|error| LayoutProblem::Unreadable(error.to_string()))?
        .len();
    let start = info.central_directory_offset + info.central_directory_size;
    let Some(size) = length
        .checked_sub(start)
        .filter(|size| *size <= MAX_TAIL_BYTES)
    else {
        return not_one_file("the end of the zip is not understood");
    };
    let tail = read_at(file, start, size)?;
    let mut tail = tail.as_slice();
    if tail.starts_with(b"PK\x06\x06") {
        // A longer ZIP64 record has room for anything after its fixed part.
        if tail.len() < 76 || u64_at(tail, 4) != 44 || &tail[56..60] != b"PK\x06\x07" {
            return not_one_file("the zip's ZIP64 record is not understood");
        }
        tail = &tail[76..];
    }
    if tail.len() < 22 || !tail.starts_with(b"PK\x05\x06") {
        return not_one_file("the end of the zip is not understood");
    }
    let comment = &tail[22..];
    let torrentzip = comment
        .strip_prefix(b"TORRENTZIPPED-")
        .is_some_and(|crc| crc.len() == 8 && crc.iter().all(u8::is_ascii_hexdigit));
    if !comment.is_empty() && !torrentzip {
        return not_one_file("the zip carries a comment");
    }
    Ok(())
}

fn unreadable<T>(reason: &str) -> Result<T, LayoutProblem> {
    Err(LayoutProblem::Unreadable(reason.to_string()))
}

/// Callers pass ranges the preflight bounded: the central directory, one local
/// header, a descriptor or the tail.
fn read_at(file: &mut File, offset: u64, length: u64) -> Result<Vec<u8>, LayoutProblem> {
    let length = usize::try_from(length)
        .map_err(|_| LayoutProblem::Unreadable("a zip header is too large".to_string()))?;
    let mut bytes = vec![0; length];
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(&mut bytes))
        .map_err(|error| LayoutProblem::Unreadable(error.to_string()))?;
    Ok(bytes)
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from(u32_at(bytes, at)) | u64::from(u32_at(bytes, at + 4)) << 32
}
