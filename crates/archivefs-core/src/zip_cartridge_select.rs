//! The one selector for "a ZIP holding exactly one cartridge ROM".
//!
//! Extracted from zipped-cartridge identity (#333) so every consumer
//! — identity inspection, launch staging and the optional Hasheous lookup —
//! accepts and refuses exactly the same archives and picks exactly the same
//! member. It reads only the central directory: no member is decompressed
//! here. Selection and hashing stay separate; each consumer hashes or stages
//! the selected member with its own bounded reader.
//!
//! Safety fixes relative to #333's copy:
//! - exact-duplicate, overlapping or header-inconsistent entries are refused
//!   (`ZipArchive::validate_header_consistency`); `zip` otherwise collapses an
//!   exact duplicate name into one index that reads the last entry's data;
//! - a member name with a leading `/` or a `:` (Windows drive prefix) is
//!   refused, as the refusal message always said (`enclosed_name` alone
//!   accepts both as relative).
//!
//! Refusals (all of the archive, never "skip and continue"): more than
//! [`MAX_ARCHIVE_MEMBERS`] entries, an unreadable entry, any encrypted entry,
//! duplicated, overlapping or header-inconsistent entries, an empty,
//! over-long, NUL, backslash, colon, non-UTF-8, absolute or traversing name,
//! duplicate names (case-insensitive), any symbolic-link entry, no
//! supported ROM for the system, more than one, a ROM declaring more than
//! [`MAX_LOOSE_ROM_BYTES`], or a declared decompression ratio above
//! [`MAX_ZIP_CARTRIDGE_RATIO`].
use crate::game_identity::{
    IdentityPlatform, IdentityStatus, MAX_ARCHIVE_MEMBERS, MAX_LOOSE_ROM_BYTES, MAX_PATH_BYTES,
    cross_platform_extension_mismatch, supported_loose_rom_format,
};
use std::fs::File;
use std::path::Path;
use zip::ZipArchive;

#[cfg(test)]
mod tests;

/// Largest decompression ratio accepted for a zipped cartridge member.
/// Deflate cannot exceed roughly 1032:1, so this only constrains other
/// methods; the absolute [`MAX_LOOSE_ROM_BYTES`] bound is the real limit.
pub const MAX_ZIP_CARTRIDGE_RATIO: u64 = 2_048;

/// Systems whose games may be a single cartridge ROM in a ZIP.
pub fn is_loose_cartridge_platform(platform: IdentityPlatform) -> bool {
    matches!(
        platform,
        IdentityPlatform::MegaDrive
            | IdentityPlatform::Snes
            | IdentityPlatform::Nes
            | IdentityPlatform::GameBoy
            | IdentityPlatform::GameBoyColor
            | IdentityPlatform::GameBoyAdvance
            | IdentityPlatform::VirtualBoy
            | IdentityPlatform::PokemonMini
            | IdentityPlatform::N64
            | IdentityPlatform::GameGear
            | IdentityPlatform::MasterSystem
            | IdentityPlatform::Sega32x
            | IdentityPlatform::ColecoVision
            | IdentityPlatform::TurboGrafx16
            | IdentityPlatform::Atari2600
            | IdentityPlatform::Atari5200
            | IdentityPlatform::Atari7800
            | IdentityPlatform::Atari8Bit
            | IdentityPlatform::AtariLynx
            | IdentityPlatform::AtariJaguar
            | IdentityPlatform::Ngp
            | IdentityPlatform::Ngpc
    )
}

/// One non-directory ZIP entry that passed every archive-wide check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidatedEntry {
    pub index: usize,
    pub name: Vec<u8>,
    pub declared: u64,
    pub compressed: u64,
}

/// The archive-wide checks every launch consumer applies before choosing
/// members (see the module docs for the list), returning the file entries.
/// Refuses the whole archive on the first problem.
pub(crate) fn validated_file_entries(
    archive: &mut ZipArchive<File>,
    members_seen: &mut usize,
) -> Result<Vec<ValidatedEntry>, (IdentityStatus, String)> {
    if archive.len() > MAX_ARCHIVE_MEMBERS {
        *members_seen = MAX_ARCHIVE_MEMBERS;
        return Err((
            IdentityStatus::ResourceLimitReached,
            ("ZIP member limit reached before identity inspection").to_string(),
        ));
    }
    // zip keys entries by name: an exact duplicate silently collapses into
    // one index that reads the *last* entry's data, so the name check below
    // would never see it. Its own consistency check refuses duplicate names,
    // local/central header disagreement and overlapping entries.
    if let Err(error) = archive.validate_header_consistency() {
        return Err((
            IdentityStatus::Invalid,
            format!("ZIP entries are duplicated, overlapping or inconsistent: {error}"),
        ));
    }
    let mut seen_names = std::collections::HashSet::new();
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        *members_seen += 1;
        let raw = match archive.by_index_raw(index) {
            Ok(raw) => raw,
            Err(error) => {
                return Err((IdentityStatus::Invalid, error.to_string()));
            }
        };
        if raw.encrypted() {
            return Err((
                IdentityStatus::Unsupported,
                ("encrypted ZIP entries are refused").to_string(),
            ));
        }
        let name_raw = raw.name_raw().to_vec();
        let name_ok = !name_raw.is_empty()
            && name_raw.len() <= MAX_PATH_BYTES
            && !name_raw.contains(&0)
            && !name_raw.contains(&b'\\')
            // `enclosed_name` treats a leading `/` as relative, so an
            // absolute name is refused explicitly (a fix relative to #333).
            && !name_raw.starts_with(b"/")
            // `enclosed_name` also ignores a Windows drive prefix (`C:x`).
            && !name_raw.contains(&b':')
            && std::str::from_utf8(&name_raw).is_ok()
            && raw.enclosed_name().is_some();
        if !name_ok {
            return Err((
                IdentityStatus::Invalid,
                ("ZIP contains an empty, absolute, drive-prefixed, traversing, over-long, NUL, backslash or non-UTF-8 member name")
                    .to_string(),
            ));
        }
        if !seen_names.insert(name_raw.to_ascii_lowercase()) {
            return Err((
                IdentityStatus::Ambiguous,
                ("ZIP contains duplicate member names; none was selected implicitly").to_string(),
            ));
        }
        if raw.is_symlink() {
            return Err((
                IdentityStatus::Unsupported,
                ("ZIP symbolic-link members are refused").to_string(),
            ));
        }
        if raw.is_dir() {
            continue;
        }
        entries.push(ValidatedEntry {
            index,
            name: name_raw,
            declared: raw.size(),
            compressed: raw.compressed_size(),
        });
    }
    Ok(entries)
}

/// The selected member, by central-directory index and exact stored name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipCartridgeMember {
    pub index: usize,
    pub name: Vec<u8>,
    /// The member's declared uncompressed size.
    pub declared: u64,
    /// The loose-ROM format the member's name was accepted as.
    pub format: &'static str,
}

/// Validates the whole ZIP directory and selects its single supported ROM
/// member. Shared by identity inspection, launch-time staging and Hasheous so
/// all apply exactly the same refusals (encryption, names, duplicates,
/// symlinks, ambiguity, size and ratio bounds).
pub fn select_zip_cartridge_member(
    archive: &mut ZipArchive<File>,
    platform: IdentityPlatform,
    members_seen: &mut usize,
) -> Result<ZipCartridgeMember, (IdentityStatus, String)> {
    let mut mismatch: Option<&'static str> = None;
    let mut candidates: Vec<(usize, Vec<u8>, u64, u64, &'static str)> = Vec::new();
    for entry in validated_file_entries(archive, members_seen)? {
        let ValidatedEntry {
            index,
            name: name_raw,
            declared,
            compressed,
        } = entry;
        let member_path = Path::new(std::str::from_utf8(&name_raw).unwrap_or_default());
        // A bare `.bin` is a candidate only inside an Atari 2600 ZIP.
        if platform == IdentityPlatform::Atari2600
            && let Some(format) =
                crate::game_identity::supported_zip_member_rom_format(member_path, platform)
            && format == "bin"
        {
            candidates.push((index, name_raw, declared, compressed, format));
            continue;
        }
        if let Some(format) = supported_loose_rom_format(member_path, platform) {
            candidates.push((index, name_raw, declared, compressed, format));
        } else if mismatch.is_none() {
            mismatch = cross_platform_extension_mismatch(member_path, platform);
        }
    }
    if candidates.is_empty() {
        if let Some(reason) = mismatch {
            return Err((IdentityStatus::Invalid, format!("ZIP member: {reason}")));
        }
        return Err((
            IdentityStatus::Missing,
            ("ZIP contains no ROM member supported for this platform").to_string(),
        ));
    }
    if candidates.len() != 1 {
        return Err((
            IdentityStatus::Ambiguous,
            ("ZIP contains multiple candidate ROM members; none was selected implicitly")
                .to_string(),
        ));
    }
    let (index, member_name, declared, compressed, format) = candidates.remove(0);
    if platform == IdentityPlatform::Atari2600
        && format == "bin"
        && let Some(problem) = crate::game_identity::atari_2600_bin_size_problem(declared)
    {
        return Err((IdentityStatus::Invalid, problem));
    }
    within_member_limits(declared, compressed)?;
    Ok(ZipCartridgeMember {
        index,
        name: member_name,
        declared,
        format,
    })
}

/// The size and decompression-ratio bounds every selected member is held to.
pub(crate) fn within_member_limits(
    declared: u64,
    compressed: u64,
) -> Result<(), (IdentityStatus, String)> {
    if declared > MAX_LOOSE_ROM_BYTES {
        return Err((
            IdentityStatus::ResourceLimitReached,
            format!(
                "ROM member declares {declared} bytes; maximum supported size is {MAX_LOOSE_ROM_BYTES} bytes"
            ),
        ));
    }
    if declared > compressed.saturating_mul(MAX_ZIP_CARTRIDGE_RATIO).max(4096) {
        return Err((
            IdentityStatus::ResourceLimitReached,
            ("ROM member decompression ratio exceeds the safety limit").to_string(),
        ));
    }
    Ok(())
}

/// Selects the single member named with one of `formats` (lower-case
/// extensions) under the same archive-wide refusals and bounds as
/// [`select_zip_cartridge_member`]. For launch only: a system whose cartridge
/// files have no identity check of their own (MSX, Commodore 64).
pub(crate) fn select_single_member_of_formats(
    archive: &mut ZipArchive<File>,
    formats: &[&'static str],
    members_seen: &mut usize,
) -> Result<ZipCartridgeMember, (IdentityStatus, String)> {
    let mut selected = None;
    for entry in validated_file_entries(archive, members_seen)? {
        let name = std::str::from_utf8(&entry.name).unwrap_or_default();
        let Some(extension) = Path::new(name).extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let Some(format) = formats
            .iter()
            .copied()
            .find(|format| format.eq_ignore_ascii_case(extension))
        else {
            continue;
        };
        if selected.is_some() {
            return Err((
                IdentityStatus::Ambiguous,
                "ZIP contains more than one cartridge; none was selected implicitly".to_string(),
            ));
        }
        selected = Some((entry, format));
    }
    let Some((entry, format)) = selected else {
        return Err((
            IdentityStatus::Missing,
            "ZIP contains no cartridge supported for this platform".to_string(),
        ));
    };
    if entry.declared == 0 {
        return Err((
            IdentityStatus::Invalid,
            "ZIP cartridge member is empty".to_string(),
        ));
    }
    within_member_limits(entry.declared, entry.compressed)?;
    Ok(ZipCartridgeMember {
        index: entry.index,
        name: entry.name,
        declared: entry.declared,
        format,
    })
}
