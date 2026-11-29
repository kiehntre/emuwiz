//! Opening a ZIP without reading all of it.

use std::io::{Read, Seek, SeekFrom};

use zip::ZipArchive;
use zip::read::{ArchiveOffset, Config};
use zip::result::ZipResult;

/// [`ZipArchive::new`], reading only the end of an ordinary ZIP.
///
/// `ZipArchive::new` looks for the directory by scanning from the start of
/// the file in case something was prepended, so it reads the whole file: a
/// full download for a game on remote storage. When the last end record in
/// the file says, without any ambiguity, exactly where the directory is, it is
/// read from there; anything else (a prefix, a joined file, ZIP64, a signature
/// in a comment, a damaged end) is left to the library's own search.
pub fn open_zip<R: Read + Seek>(mut reader: R) -> ZipResult<ZipArchive<R>> {
    if directory_is_exact(&mut reader).unwrap_or(false) {
        let config = Config {
            archive_offset: ArchiveOffset::Known(0),
        };
        if ZipArchive::with_config(config, &mut reader).is_ok() {
            return ZipArchive::with_config(config, reader);
        }
    }
    ZipArchive::new(reader)
}

/// Whether the last end-record signature in the file is a plain one-disk,
/// non-ZIP64 record that ends the file and whose directory ends exactly where
/// the record starts.
fn directory_is_exact<R: Read + Seek>(reader: &mut R) -> std::io::Result<bool> {
    const RECORD: usize = 22;
    const LONGEST: u64 = RECORD as u64 + 0xFFFF;
    let length = reader.seek(SeekFrom::End(0))?;
    let start = length.saturating_sub(LONGEST);
    reader.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    reader.take(LONGEST).read_to_end(&mut tail)?;
    let Some(at) = tail.windows(4).rposition(|bytes| bytes == b"PK\x05\x06") else {
        return Ok(false);
    };
    let Some(record) = tail.get(at..at + RECORD) else {
        return Ok(false);
    };
    let u16_at = |i: usize| u16::from_le_bytes([record[i], record[i + 1]]);
    let u32_at =
        |i: usize| u32::from_le_bytes([record[i], record[i + 1], record[i + 2], record[i + 3]]);
    let plain = u16_at(4) == 0
        && u16_at(6) == 0
        && u16_at(8) == u16_at(10)
        && u16_at(10) != u16::MAX
        && u32_at(12) != u32::MAX
        && u32_at(16) != u32::MAX;
    let ends_the_file = at + RECORD + usize::from(u16_at(20)) == tail.len();
    let directory_end = u64::from(u32_at(12)) + u64::from(u32_at(16));
    Ok(plain && ends_the_file && directory_end == start + at as u64)
}

#[cfg(test)]
mod tests {
    use super::open_zip;
    use std::io::{Cursor, Read, Seek, SeekFrom};

    struct Counting<'a>(Cursor<Vec<u8>>, &'a mut u64);

    impl Read for Counting<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let read = self.0.read(buffer)?;
            *self.1 += read as u64;
            Ok(read)
        }
    }

    impl Seek for Counting<'_> {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(position)
        }
    }

    fn zip() -> Vec<u8> {
        let data = vec![7_u8; 4 * 1024 * 1024];
        crate::synthetic_media::stored_zip(&[("a.bin", &data), ("b.bin", b"b")])
    }

    #[test]
    fn opening_a_zip_reads_its_index_and_not_its_contents() {
        let mut read = 0;
        let archive = open_zip(Counting(Cursor::new(zip()), &mut read)).unwrap();
        assert_eq!(archive.len(), 2);
        drop(archive);
        assert!(read < 300 * 1024, "{read} bytes");
    }

    #[test]
    fn a_zip_with_something_before_it_still_opens() {
        let mut bytes = vec![0x55_u8; 5000];
        bytes.extend(zip());
        let mut archive = open_zip(Cursor::new(bytes)).unwrap();
        let mut member = Vec::new();
        archive
            .by_name("b.bin")
            .unwrap()
            .read_to_end(&mut member)
            .unwrap();
        assert_eq!(member, b"b");
    }

    /// Whatever the library makes of an odd file, this opens the same.
    #[test]
    fn odd_zips_open_exactly_as_the_library_opens_them() {
        let one = crate::synthetic_media::stored_zip(&[("one.bin", b"1")]);
        let two = crate::synthetic_media::stored_zip(&[("two.bin", b"2"), ("more.bin", b"3")]);
        let mut joined = one.clone();
        joined.extend(&two);
        let mut cut = two.clone();
        cut.truncate(two.len() - 5);
        let mut trailing = two.clone();
        trailing.extend([0_u8; 9]);
        // A second end-record signature inside the comment.
        let mut commented = two.clone();
        let end = commented.len();
        commented[end - 2] = 4;
        commented.extend(b"PK\x05\x06");
        for bytes in [one, two, joined, cut, trailing, commented] {
            let names = |archive: zip::result::ZipResult<zip::ZipArchive<_>>| {
                archive
                    .map(|a| {
                        format!(
                            "{:?}",
                            a.file_names()
                                .map(|n| n.map(|n| n.into_owned()).ok())
                                .collect::<Vec<_>>()
                        )
                    })
                    .map_err(|_: zip::result::ZipError| ())
            };
            assert_eq!(
                names(open_zip(Cursor::new(bytes.clone()))),
                names(zip::ZipArchive::new(Cursor::new(bytes)))
            );
        }
    }

    #[test]
    fn something_that_is_no_zip_is_still_refused() {
        assert!(open_zip(Cursor::new(vec![0_u8; 5000])).is_err());
    }
}
