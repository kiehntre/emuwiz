//! The usual checksums of a byte buffer or a stream, from the hashers
//! EmuWiz already uses.

use crate::identity_source::hashing::Crc32;
use md5::{Digest, Md5};
use sha1::Sha1;
use sha2::Sha256;

/// Lower-case hex digests, as DAT files and most tools print them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checksums {
    pub crc32: String,
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
}

pub fn of(bytes: &[u8]) -> Checksums {
    let mut summer = Summer::new();
    summer.update(bytes);
    summer.finish()
}

/// All four digests worked out together over bytes fed in order, so a large
/// file is read once.
#[derive(Default)]
pub struct Summer {
    crc32: Crc32,
    md5: Md5,
    sha1: Sha1,
    sha256: Sha256,
}

impl Summer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.crc32.update(bytes);
        self.md5.update(bytes);
        self.sha1.update(bytes);
        self.sha256.update(bytes);
    }

    pub fn finish(self) -> Checksums {
        Checksums {
            crc32: self.crc32.finish_hex(),
            md5: hex(&self.md5.finalize()),
            sha1: hex(&self.sha1.finalize()),
            sha256: hex(&self.sha256.finalize()),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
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

    #[test]
    fn streamed_pieces_give_the_same_digests() {
        let text = b"The quick brown fox jumps over the lazy dog";
        let mut summer = Summer::new();
        for piece in text.chunks(5) {
            summer.update(piece);
        }
        assert_eq!(summer.finish(), of(text));
        assert_eq!(of(b"").crc32, "00000000");
        assert_eq!(of(b"").md5, "d41d8cd98f00b204e9800998ecf8427e");
    }
}
