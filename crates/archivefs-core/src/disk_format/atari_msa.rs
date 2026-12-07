//! Atari ST Magic Shadow Archiver image (`.msa`).
//!
//! # What the format is
//!
//! MSA is an Atari ST disk-archiving format: a 10-byte big-endian header,
//! then one record per track, each a 2-byte big-endian data length followed
//! by that many bytes (the raw track, or a run-length-encoded form of it when
//! shorter). It exists only for Atari ST floppies, so a valid one settles the
//! platform.
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0x00   | 2    | signature, `0x0E0F` |
//! | 0x02   | 2    | sectors per track |
//! | 0x04   | 2    | sides minus one (0 or 1) |
//! | 0x06   | 2    | first track |
//! | 0x08   | 2    | last track |
//!
//! # What is validated, and what is not
//!
//! Validated: the signature; a geometry an Atari ST drive could produce; a
//! track range inside a real disk; a size bound; and that the chain of track
//! records is internally consistent - every length non-zero, no longer than an
//! uncompressed track, entirely inside the file, and the chain ending exactly
//! at the end of the file. Only the 2-byte length fields are read.
//!
//! Not validated, and deliberately not read: track data. Nothing is
//! decompressed or reconstructed.

use std::sync::atomic::AtomicBool;

use super::{
    BoundedReader, DiskFormat, DiskFormatContext, DiskFormatEvidence, DiskFormatRefusal,
    FLOPPY_SECTOR_BYTES, confidence_for,
};

const SIGNATURE: u16 = 0x0E0F;
const HEADER_BYTES: usize = 10;
const SECTORS_PER_TRACK: std::ops::RangeInclusive<u16> = 8..=12;
/// The last track an Atari ST drive could write (tracks are numbered from 0).
const LAST_TRACK: u16 = 85;

/// The largest MSA file a real disk can produce: every track uncompressed.
pub(super) const MAX_MSA_BYTES: u64 =
    HEADER_BYTES as u64 + 2 * (LAST_TRACK as u64 + 1) * (2 + 12 * FLOPPY_SECTOR_BYTES as u64);

/// What one MSA header declared, and how many track records were walked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsaLayout {
    pub sectors_per_track: u16,
    pub sides: u16,
    pub first_track: u16,
    pub last_track: u16,
    pub track_records: usize,
    pub compressed_tracks: usize,
}

pub(super) fn inspect(
    reader: &mut BoundedReader<'_>,
    context: DiskFormatContext<'_>,
    cancel: Option<&AtomicBool>,
) -> DiskFormatEvidence {
    match validate(reader, cancel) {
        Ok(layout) => {
            let format = DiskFormat::AtariStMsa;
            let (confidence, conclusive) = confidence_for(format, context);
            let mut evidence = vec![
                format!(
                    "MSA signature 0x0E0F; tracks {}..={} x {} side(s) x {} sectors",
                    layout.first_track, layout.last_track, layout.sides, layout.sectors_per_track
                ),
                format!(
                    "Track table: {} record(s) walked, {} run-length encoded, ending exactly at \
                     the end of the file",
                    layout.track_records, layout.compressed_tracks
                ),
                "MSA is written only for Atari ST floppies, so a valid archive settles the \
                 platform on its own"
                    .to_string(),
                "Track data was not read or decompressed: only the record lengths were walked"
                    .to_string(),
            ];
            if let Some(folder) = context.folder_platform
                && folder != format.platform()
            {
                evidence.push(format!(
                    "The containing folder names {folder} instead, so the archive and the \
                     folder disagree"
                ));
            }
            DiskFormatEvidence {
                format: Some(format),
                platform: Some(format.platform()),
                confidence,
                conclusive,
                evidence,
                bytes_inspected: reader.bytes_read(),
                refusal: None,
                metadata: None,
                read_via_symlink: false,
            }
        }
        Err(refusal) => {
            let mut refused = DiskFormatEvidence::refused(refusal);
            refused.bytes_inspected = reader.bytes_read();
            refused
        }
    }
}

fn be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

pub(super) fn validate(
    reader: &mut BoundedReader<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<MsaLayout, DiskFormatRefusal> {
    let length = reader.len();
    let minimum = (HEADER_BYTES + 3) as u64;
    if length < minimum {
        return Err(DiskFormatRefusal::TooSmall { length, minimum });
    }
    if length > MAX_MSA_BYTES {
        return Err(DiskFormatRefusal::TooLarge {
            length,
            maximum: MAX_MSA_BYTES,
        });
    }
    if super::cancelled(cancel) {
        return Err(DiskFormatRefusal::Cancelled);
    }
    let malformed = |detail: String| DiskFormatRefusal::Malformed { detail };
    let header = reader.read_exact_at(0, HEADER_BYTES)?;
    let field = |offset| be_u16(&header, offset).ok_or_else(|| malformed("short header".into()));
    if field(0)? != SIGNATURE {
        return Err(malformed(
            "the file does not begin with the MSA 0x0E0F signature".into(),
        ));
    }
    let sectors_per_track = field(2)?;
    if !SECTORS_PER_TRACK.contains(&sectors_per_track) {
        return Err(malformed(format!(
            "{sectors_per_track} sectors per track is outside the Atari ST range {SECTORS_PER_TRACK:?}"
        )));
    }
    let sides_minus_one = field(4)?;
    if sides_minus_one > 1 {
        return Err(malformed(format!(
            "the side field is {sides_minus_one}; an Atari ST disk has one or two sides"
        )));
    }
    let sides = sides_minus_one + 1;
    let first_track = field(6)?;
    let last_track = field(8)?;
    if first_track > last_track || last_track > LAST_TRACK {
        return Err(malformed(format!(
            "track range {first_track}..={last_track} is not inside 0..={LAST_TRACK}"
        )));
    }
    let track_bytes = u64::from(sectors_per_track) * u64::from(FLOPPY_SECTOR_BYTES);
    let records = usize::from(last_track - first_track + 1) * usize::from(sides);
    let mut offset = HEADER_BYTES as u64;
    let mut compressed = 0;
    for index in 0..records {
        if super::cancelled(cancel) {
            return Err(DiskFormatRefusal::Cancelled);
        }
        // Only the 2-byte record lengths are read, at offsets bounded by
        // MAX_MSA_BYTES (checked above), never track data.
        let raw = reader.read_exact_at_with_offset_limit(offset, 2, MAX_MSA_BYTES)?;
        let size = u64::from(be_u16(&raw, 0).ok_or_else(|| malformed("short track".into()))?);
        if size == 0 || size > track_bytes {
            return Err(malformed(format!(
                "track record {index} declares {size} bytes; a track holds 1..={track_bytes}"
            )));
        }
        if size < track_bytes {
            compressed += 1;
        }
        offset = offset
            .checked_add(2 + size)
            .filter(|end| *end <= length)
            .ok_or_else(|| {
                malformed(format!(
                    "track record {index} runs past the end of the file"
                ))
            })?;
    }
    if offset != length {
        return Err(DiskFormatRefusal::GeometryMismatch {
            declared_bytes: offset,
            actual_bytes: length,
        });
    }
    Ok(MsaLayout {
        sectors_per_track,
        sides,
        first_track,
        last_track,
        track_records: records,
        compressed_tracks: compressed,
    })
}

#[cfg(test)]
mod tests {
    use crate::disk_format::{
        DiskFormat, DiskFormatContext, DiskFormatRefusal, inspect_disk_format,
    };
    use crate::safe_read::TrustedRoots;

    /// A synthetic MSA: header plus `tracks * sides` records of `sizes`.
    pub(crate) fn msa(spt: u16, sides_minus_one: u16, first: u16, last: u16, size: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        for value in [0x0E0F, spt, sides_minus_one, first, last] {
            bytes.extend_from_slice(&u16::to_be_bytes(value));
        }
        let records = usize::from(last - first + 1) * usize::from(sides_minus_one + 1);
        for record in 0..records {
            bytes.extend_from_slice(&size.to_be_bytes());
            bytes.extend((0..size).map(|i| (i as usize + record) as u8));
        }
        bytes
    }

    fn inspect(bytes: &[u8]) -> crate::disk_format::DiskFormatEvidence {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.msa");
        std::fs::write(&path, bytes).unwrap();
        inspect_disk_format(
            &path,
            &TrustedRoots::none(),
            DiskFormatContext::default(),
            None,
        )
    }

    #[test]
    fn a_consistent_msa_is_recognised_and_settles_the_platform() {
        for bytes in [msa(9, 1, 0, 79, 9 * 512), msa(10, 0, 0, 81, 700)] {
            let evidence = inspect(&bytes);
            assert_eq!(
                evidence.format,
                Some(DiskFormat::AtariStMsa),
                "{evidence:?}"
            );
            assert_eq!(evidence.platform, Some("AtariST"));
            assert!(DiskFormat::AtariStMsa.proves_platform());
        }
    }

    #[test]
    fn bad_magic_geometry_track_chain_or_size_is_refused() {
        let good = msa(9, 1, 0, 79, 9 * 512);
        let mut bad_magic = good.clone();
        bad_magic[0] = 0x0F;
        let mut trailing = good.clone();
        trailing.push(0);
        let mut truncated = good.clone();
        truncated.truncate(good.len() - 1);
        for (label, bytes) in [
            ("magic", bad_magic),
            ("sectors", msa(30, 1, 0, 79, 100)),
            ("sides", msa(9, 2, 0, 3, 100)),
            ("range", msa(9, 0, 5, 90, 100)),
            ("oversized track", msa(9, 0, 0, 3, 9 * 512 + 1)),
            ("empty track", msa(9, 0, 0, 3, 0)),
            ("trailing", trailing),
            ("truncated", truncated),
            ("tiny", vec![0x0E, 0x0F]),
        ] {
            let evidence = inspect(&bytes);
            assert_eq!(evidence.format, None, "{label}: {evidence:?}");
            assert!(evidence.refusal.is_some(), "{label}");
        }
        let huge = vec![0_u8; (super::MAX_MSA_BYTES + 1) as usize];
        assert!(matches!(
            inspect(&huge).refusal,
            Some(DiskFormatRefusal::TooLarge { .. })
        ));
    }
}
