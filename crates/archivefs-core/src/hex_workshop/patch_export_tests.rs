//! Patch export: every patch is checked against the existing appliers and
//! the existing inspector, with literal wire bytes where the format is fixed.

use super::*;
use crate::standalone_patch::{
    PatchInspectionState, StandalonePatchFormat, apply_bps, apply_ips, inspect_standalone_patch,
};

fn both(original: &[u8], edited: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let ips = create(PatchKind::Ips, original, edited).expect("IPS export");
    let bps = create(PatchKind::Bps, original, edited).expect("BPS export");
    assert_eq!(apply_ips(original, &ips).unwrap(), edited);
    assert_eq!(apply_bps(original, &bps).unwrap(), edited);
    (ips, bps)
}

#[test]
fn a_byte_edit_gives_the_classic_ips_record() {
    let (ips, _) = both(b"abcdefghi", b"aXYdefghi");
    assert_eq!(ips, b"PATCH\0\0\x01\0\x02XYEOF");
}

#[test]
fn distant_edits_become_separate_records() {
    let (ips, _) = both(b"abcdefghijk", b"Xbcdefghijy");
    assert_eq!(ips, b"PATCH\0\0\0\0\x01X\0\0\x0a\0\x01yEOF");
}

#[test]
fn nearby_edits_share_one_record() {
    let (ips, _) = both(b"abcdefghi", b"XbXdXfghi");
    assert_eq!(ips, b"PATCH\0\0\0\0\x05XbXdXEOF");
}

/// Codex P2 on #620: every other byte changed gave one BPS action per
/// byte, past `MAX_RECORDS`, so EmuWiz could not inspect its own export.
#[test]
fn every_other_byte_changed_stays_within_the_record_limit() {
    let original = vec![0u8; 1_000_001];
    let edited: Vec<u8> = (0..original.len()).map(|at| (at % 2) as u8).collect();
    let (ips, bps) = both(&original, &edited);
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [("alt.ips", ips), ("alt.bps", bps)] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let inspection = inspect_standalone_patch(&path).unwrap();
        assert_eq!(inspection.state, PatchInspectionState::Valid, "{name}");
    }
}

#[test]
fn changes_too_scattered_for_any_inspectable_patch_are_refused() {
    let gap = COALESCE_GAP + 1;
    let original = vec![0u8; (MAX_RECORDS + 1) * gap];
    let mut edited = original.clone();
    for at in (0..edited.len()).step_by(gap) {
        edited[at] = 1;
    }
    for kind in [PatchKind::Ips, PatchKind::Bps] {
        assert_eq!(
            create(kind, &original, &edited),
            Err(PatchExportError::TooManyChanges),
            "{kind:?}"
        );
    }
}

#[test]
fn a_longer_copy_writes_its_whole_new_tail_including_zero_bytes() {
    let (ips, _) = both(b"abc", b"abcd\0\0");
    assert_eq!(ips, b"PATCH\0\0\x03\0\x03d\0\0EOF");
}

#[test]
fn a_shorter_copy_carries_its_size() {
    let (ips, _) = both(b"abcdefghi", b"abcdeZ");
    assert_eq!(ips, b"PATCH\0\0\x05\0\x01ZEOF\0\0\x06");
}

#[test]
fn identical_copies_make_no_patch() {
    for kind in [PatchKind::Ips, PatchKind::Bps] {
        assert_eq!(
            create(kind, b"same", b"same"),
            Err(PatchExportError::NoChanges)
        );
    }
}

#[test]
fn a_record_never_starts_at_the_offset_that_spells_eof() {
    let original = vec![0u8; IPS_EOF_OFFSET + 16];
    let mut edited = original.clone();
    edited[IPS_EOF_OFFSET] = 0x77;
    let (ips, _) = both(&original, &edited);
    assert_eq!(&ips[5..8], &[0x45, 0x4F, 0x45], "starts one byte early");
    assert_eq!(&ips[8..10], &[0, 2]);
    assert_eq!(&ips[10..12], &[0, 0x77]);
}

#[test]
fn long_changes_are_split_into_records_ips_can_hold() {
    let original = vec![0u8; 0x2_0005];
    let edited = vec![0xFFu8; 0x2_0005];
    let (ips, _) = both(&original, &edited);
    // Three records: 0xFFFF + 0xFFFF + 7 bytes, each with a 5-byte header.
    assert_eq!(ips.len(), 5 + 3 * 5 + 0x2_0005 + 3);
}

#[test]
fn ips_refuses_files_it_cannot_address() {
    let original = vec![0u8; 4];
    let edited = vec![1u8; IPS_LIMIT];
    assert_eq!(
        create(PatchKind::Ips, &original, &edited),
        Err(PatchExportError::BeyondIpsRange)
    );
}

#[test]
fn bps_variable_integers_match_the_format() {
    for (value, bytes) in [
        (0u64, vec![0x80u8]),
        (127, vec![0xFF]),
        (128, vec![0x00, 0x80]),
        (16_511, vec![0x7F, 0xFF]),
        (16_512, vec![0x00, 0x00, 0x80]),
    ] {
        let mut out = Vec::new();
        write_var(&mut out, value);
        assert_eq!(out, bytes, "{value}");
    }
}

#[test]
fn bps_footer_names_the_original_and_the_result() {
    let (_, bps) = both(b"abcdefghi", b"abcXefghijk");
    let footer = &bps[bps.len() - 12..];
    assert_eq!(footer[0..4], crc32(b"abcdefghi").to_le_bytes());
    assert_eq!(footer[4..8], crc32(b"abcXefghijk").to_le_bytes());
    assert_eq!(footer[8..12], crc32(&bps[..bps.len() - 4]).to_le_bytes());
}

#[test]
fn the_existing_inspector_accepts_exported_patches() {
    let dir = tempfile::tempdir().unwrap();
    let original = b"The quick brown fox".to_vec();
    let edited = b"The quick green fox!".to_vec();
    let (ips, bps) = both(&original, &edited);
    for (name, bytes, format) in [
        ("edit.ips", ips, StandalonePatchFormat::Ips),
        ("edit.bps", bps, StandalonePatchFormat::Bps),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let inspection = inspect_standalone_patch(&path).unwrap();
        assert_eq!(inspection.format, format, "{name}");
        assert_eq!(inspection.state, PatchInspectionState::Valid, "{name}");
    }
    let inspection = inspect_standalone_patch(dir.path().join("edit.bps")).unwrap();
    assert_eq!(inspection.source_size, Some(original.len() as u64));
    assert_eq!(inspection.target_size, Some(edited.len() as u64));
    assert_eq!(inspection.source_crc32, Some(crc32(&original)));
    assert_eq!(inspection.target_crc32, Some(crc32(&edited)));
}

/// Deterministic pseudo-random pairs: scattered edits, growth and shrinking.
#[test]
fn random_edits_round_trip_through_both_formats() {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..300 {
        let len = (next() % 600) as usize;
        let original: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        let mut edited = original.clone();
        for _ in 0..(next() % 12) {
            if edited.is_empty() {
                break;
            }
            let at = (next() as usize) % edited.len();
            let run = 1 + (next() as usize) % 40;
            for byte in edited.iter_mut().skip(at).take(run) {
                *byte = next() as u8;
            }
        }
        match next() % 3 {
            0 => edited.extend((0..next() % 50).map(|_| next() as u8)),
            1 => edited.truncate(edited.len().saturating_sub((next() % 50) as usize)),
            _ => {}
        }
        if edited == original || edited.is_empty() {
            continue;
        }
        both(&original, &edited);
    }
}
