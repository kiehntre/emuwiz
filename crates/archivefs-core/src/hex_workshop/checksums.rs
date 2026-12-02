//! The usual checksums of a byte buffer, from the helpers EmuWiz already has.

use crate::folder_platform_check::sha1_hex;
use crate::identity_source::hashing::Crc32;
use crate::memory_card_manager::sha256_hex;
use md5::{Digest, Md5};

/// Lower-case hex digests, as DAT files and most tools print them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checksums {
    pub crc32: String,
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
}

pub fn of(bytes: &[u8]) -> Checksums {
    Checksums {
        crc32: Crc32::of(bytes),
        md5: Md5::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        sha1: sha1_hex(bytes),
        sha256: sha256_hex(bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_vectors() {
        let sums = of(b"The quick brown fox jumps over the lazy dog");
        assert_eq!(sums.crc32, "414fa339");
        assert_eq!(sums.md5, "9e107d9d372bb6826bd81d3542a419d6");
        assert_eq!(sums.sha1, "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12");
        assert_eq!(
            sums.sha256,
            "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592"
        );
    }
}
