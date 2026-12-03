//! Blank disks a player adds to a game to save onto, where the game came with
//! none.
//!
//! One is offered only where its format is established: a formatted 1541 disk
//! (`.d64`) for the Commodore games EmuWiz keeps private disks of. Its bytes are
//! those `c1541 -format` writes.

use std::path::Path;

const TRACKS: usize = 35;
const SECTOR: usize = 256;
const DIRECTORY_TRACK: usize = 18;
/// Longest disk name a 1541 writes.
const LONGEST: usize = 16;

/// A kept disk's folder that starts with this holds a disk the player added.
pub(crate) const ADDED: &str = "save-";

fn sectors(track: usize) -> usize {
    match track {
        ..=17 => 21,
        18..=24 => 19,
        25..=30 => 18,
        _ => 17,
    }
}

/// The format of a blank disk for the game `content`, if there is one its
/// emulator takes in the same drive as the game's own.
pub fn format_for(platform_id: &str, content: &Path) -> Option<&'static str> {
    let has = |format: &str| {
        content
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(format))
    };
    // A 3.5" drive, for a `.d81`, does not take it.
    (matches!(platform_id, "Commodore 64" | "Commodore 128")
        && ["d64", "g64", "d71"].into_iter().any(has))
    .then_some("d64")
}

/// `name` if it can name a disk: letters, digits, spaces, `-` and `_`.
pub(crate) fn checked_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_');
    if name.is_empty() || name.len() > LONGEST || !name.chars().all(plain) {
        return Err(format!(
            "a save disk needs a name of up to {LONGEST} letters, digits, spaces, - or _"
        ));
    }
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return Err("a save disk's name starts with a letter or digit".into());
    }
    Ok(name)
}

/// An empty formatted 1541 disk called `name`.
pub(crate) fn blank_d64(name: &str, id: [u8; 2]) -> Vec<u8> {
    let before: usize = (1..DIRECTORY_TRACK).map(sectors).sum();
    let total: usize = (1..=TRACKS).map(sectors).sum();
    let mut disk = vec![0u8; total * SECTOR];
    let map = &mut disk[before * SECTOR..(before + 2) * SECTOR];
    map[..4].copy_from_slice(&[DIRECTORY_TRACK as u8, 1, b'A', 0]);
    for track in 1..=TRACKS {
        let mut free = (1u32 << sectors(track)) - 1;
        if track == DIRECTORY_TRACK {
            // This sector and the directory's first.
            free &= !0b11;
        }
        let at = 4 * track;
        map[at] = free.count_ones() as u8;
        map[at + 1..at + 4].copy_from_slice(&free.to_le_bytes()[..3]);
    }
    map[0x90..0xAB].fill(0xA0);
    for (to, letter) in map[0x90..0x90 + LONGEST].iter_mut().zip(name.bytes()) {
        // PETSCII has its plain letters where ASCII has capitals; `_` is an
        // arrow there.
        *to = match letter.to_ascii_uppercase() {
            b'_' => b'-',
            other => other,
        };
    }
    map[0xA2..0xA4].copy_from_slice(&id);
    map[0xA5..0xA7].copy_from_slice(b"2A");
    // The directory, whose first sector is its last.
    map[SECTOR + 1] = 0xFF;
    disk
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn a_blank_disk_is_what_c1541_formats() {
        // SHA-256 of `c1541 -format "my saves,e1" d64`.
        let digest = Sha256::digest(blank_d64("my saves", *b"E1"));
        let digest: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            digest,
            "ff3fa1a6084e46b241a077267d9ae2ca2e0858bd44fa1c4d12c3f96cc12cafd9"
        );
    }

    #[test]
    fn it_is_offered_only_where_the_drive_takes_it() {
        for game in ["a.d64", "a.G64", "a.d71"] {
            for system in ["Commodore 64", "Commodore 128"] {
                assert_eq!(format_for(system, Path::new(game)), Some("d64"));
            }
            assert_eq!(format_for("Amiga", Path::new(game)), None);
        }
        for game in ["a.d81", "a.crt", "a.tap", "a.zip", "a"] {
            assert_eq!(format_for("Commodore 64", Path::new(game)), None);
        }
    }

    #[test]
    fn only_a_plain_name_is_taken() {
        assert_eq!(checked_name(" My saves-1 ").unwrap(), "My saves-1");
        for name in [
            "",
            "  ",
            "../up",
            "a/b",
            "a\nb",
            ".hidden",
            "-x",
            "é",
            "12345678901234567",
        ] {
            assert!(checked_name(name).is_err(), "{name}");
        }
    }
}
