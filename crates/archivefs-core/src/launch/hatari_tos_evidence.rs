//! Trusted TOS references for Hatari from the user's own TOSEC firmware DATs.
//!
//! [`crate::patch_manager::inspect_hatari_game`] marks a configured TOS image
//! `Verified` only when its SHA-256 equals a supplied
//! [`HatariTosReference`]; with none, every present ROM stays
//! `PresentUnverified`. EmuWiz embeds no TOS hash table. This module turns an
//! exact match of the configured TOS file in a registered TOSEC *Atari ST
//! firmware* catalogue into such a reference:
//!
//! - the file is read once (no symlink, bounded) and SHA-1, MD5, CRC32 and
//!   SHA-256 are computed from the same bytes;
//! - some entry's SHA-1 must match, with its size and any declared MD5/CRC32
//!   agreeing;
//! - every catalogue that lists the hash must be a confident TOSEC
//!   classification of `Atari ST` in the firmware category: a match anywhere
//!   else yields no reference at all.
//!
//! The reference carries the SHA-256 of exactly the bytes that matched, so
//! the inspector's own re-hash at preflight fails closed if the file changes.
//! The entry title is display-only. An unknown TOS keeps the existing
//! `PresentUnverified` warning.

use std::io::Read;
use std::path::Path;

use md5::Md5;
use sha1::Sha1;
use sha2::Sha256;

use crate::dat::model::ChecksumAlgorithm;
use crate::dat::tosec_release_pack::{TosecFriendlyCategory, classify_tosec_catalogue_name};
use crate::identity_source::hashing::Crc32;
use crate::identity_source::tosec::{
    ImportedTosecSource, lookup_tosec, parse_tosec_filename_metadata,
};
use crate::patch_manager::HatariTosReference;

/// TOS images are 192-512 KiB; anything far larger is not one.
const MAX_TOS_BYTES: u64 = 4 * 1024 * 1024;
const ATARI_ST_SYSTEM: &str = "Atari ST";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read_tos(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_TOS_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_TOS_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == metadata.len()).then_some(bytes)
}

/// The trusted references for the TOS image at `tos_path`: one, when it
/// exactly matches a registered TOSEC Atari ST firmware entry and nothing
/// else; otherwise none.
pub fn hatari_tos_references(
    tos_path: &Path,
    sources: &[ImportedTosecSource],
) -> Vec<HatariTosReference> {
    if sources.is_empty() {
        return Vec::new();
    }
    let Some(bytes) = read_tos(tos_path) else {
        return Vec::new();
    };
    let sha1 = hex(&<Sha1 as sha1::Digest>::digest(&bytes));
    let md5 = hex(&<Md5 as md5::Digest>::digest(&bytes));
    let mut crc = Crc32::new();
    crc.update(&bytes);
    let crc32 = crc.finish_hex();
    let size = bytes.len() as u64;
    let mut titles = Vec::new();
    for source in sources {
        let entries = lookup_tosec(&source.index, ChecksumAlgorithm::Sha1, &sha1);
        if entries.is_empty() {
            continue;
        }
        let classification = classify_tosec_catalogue_name(&source.system_name);
        if !classification.confident
            || classification.system != ATARI_ST_SYSTEM
            || classification.category != TosecFriendlyCategory::FirmwareSystemSoftware
        {
            // The same bytes catalogued as anything but Atari ST firmware.
            return Vec::new();
        }
        for rom in entries {
            let agrees = |algorithm: ChecksumAlgorithm, value: &str| {
                rom.checksums
                    .iter()
                    .filter(|checksum| checksum.algorithm == algorithm)
                    .all(|checksum| checksum.value.eq_ignore_ascii_case(value))
            };
            if rom.size_bytes != Some(size)
                || !agrees(ChecksumAlgorithm::Md5, &md5)
                || !agrees(ChecksumAlgorithm::Crc32, &crc32)
            {
                return Vec::new();
            }
            let metadata = parse_tosec_filename_metadata(&rom.game_name);
            titles.push(if metadata.title.is_empty() {
                rom.game_name.clone()
            } else {
                metadata.title
            });
        }
    }
    titles.sort();
    titles.dedup();
    let [title] = titles.as_slice() else {
        // No match, or one file catalogued under different firmware names.
        return Vec::new();
    };
    vec![HatariTosReference {
        sha256: hex(&<Sha256 as sha2::Digest>::digest(&bytes)),
        version: Some(title.clone()),
        region: None,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity_source::tosec::import_tosec_dat;

    const TOS: &[u8] = b"synthetic TOS image bytes for a reference test";

    fn dat(dir: &Path, file: &str, header: &str, entry: &str, bytes: &[u8]) -> ImportedTosecSource {
        let mut crc = Crc32::new();
        crc.update(bytes);
        let path = dir.join(file);
        std::fs::write(
            &path,
            format!(
                r#"<?xml version="1.0"?>
<datafile><header><name>{header}</name><description>{header} (TOSEC-v2025-01-15)</description><category>TOSEC</category><version>2025-01-15</version><author>Tester</author><homepage>TOSEC</homepage></header>
<game name="{entry}"><description>{entry}</description><rom name="{entry}.img" size="{}" crc="{}" md5="{}" sha1="{}"/></game></datafile>"#,
                bytes.len(),
                crc.finish_hex(),
                hex(&<Md5 as md5::Digest>::digest(bytes)),
                hex(&<Sha1 as sha1::Digest>::digest(bytes)),
            ),
        )
        .unwrap();
        import_tosec_dat(&path).unwrap()
    }

    #[test]
    fn an_exact_atari_st_firmware_match_becomes_a_sha256_reference() {
        let dir = tempfile::tempdir().unwrap();
        let tos = dir.path().join("whatever-name.img");
        std::fs::write(&tos, TOS).unwrap();
        let firmware = dat(
            dir.path(),
            "fw.dat",
            "Atari ST - Firmware",
            "TOS v1.04 (1989)(Atari)(US)",
            TOS,
        );
        let references = hatari_tos_references(&tos, &[firmware]);
        assert_eq!(references.len(), 1);
        assert_eq!(
            references[0].sha256,
            hex(&<Sha256 as sha2::Digest>::digest(TOS))
        );
        assert!(references[0].version.as_deref().unwrap().contains("TOS"));
    }

    #[test]
    fn unknown_foreign_or_changed_tos_gets_no_reference() {
        let dir = tempfile::tempdir().unwrap();
        let tos = dir.path().join("tos.img");
        std::fs::write(&tos, TOS).unwrap();
        let firmware = dat(
            dir.path(),
            "fw.dat",
            "Atari ST - Firmware",
            "TOS v1.04 (1989)(Atari)(US)",
            TOS,
        );
        // Not catalogued at all.
        let other = dat(
            dir.path(),
            "other.dat",
            "Atari ST - Firmware",
            "TOS v2.06 (1991)(Atari)",
            b"different bytes",
        );
        assert!(hatari_tos_references(&tos, std::slice::from_ref(&other)).is_empty());
        // Also catalogued as another system: ambiguous, no reference.
        let foreign = dat(
            dir.path(),
            "foreign.dat",
            "Atari 8bit - Firmware",
            "OS (1983)(Atari)",
            TOS,
        );
        assert!(hatari_tos_references(&tos, &[firmware.clone(), foreign]).is_empty());
        // A games catalogue is not firmware evidence.
        let games = dat(
            dir.path(),
            "games.dat",
            "Atari ST - Games - [ST]",
            "Game (1989)(Atari)",
            TOS,
        );
        assert!(hatari_tos_references(&tos, &[games]).is_empty());
        // No catalogues, or a symlinked TOS: nothing.
        assert!(hatari_tos_references(&tos, &[]).is_empty());
        let link = dir.path().join("link.img");
        std::os::unix::fs::symlink(&tos, &link).unwrap();
        assert!(hatari_tos_references(&link, std::slice::from_ref(&firmware)).is_empty());
    }
}
