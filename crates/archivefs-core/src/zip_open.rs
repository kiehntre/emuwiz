//! Opening a ZIP without reading all of it.

use std::io::{Read, Seek};

use zip::ZipArchive;
use zip::read::{ArchiveOffset, Config};
use zip::result::ZipResult;

/// [`ZipArchive::new`], reading only the end of an ordinary ZIP.
///
/// `ZipArchive::new` looks for the directory by scanning from the start of
/// the file in case something was prepended, so it reads the whole file: a
/// full download for a game on remote storage. The directory is looked for
/// first where the ZIP's end record says it is; only if it is not there is the
/// library's own search used, so every ZIP opens exactly as it did before.
pub fn open_zip<R: Read + Seek>(mut reader: R) -> ZipResult<ZipArchive<R>> {
    let config = Config {
        archive_offset: ArchiveOffset::Known(0),
    };
    if ZipArchive::with_config(config, &mut reader).is_ok() {
        ZipArchive::with_config(config, reader)
    } else {
        ZipArchive::new(reader)
    }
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

    #[test]
    fn something_that_is_no_zip_is_still_refused() {
        assert!(open_zip(Cursor::new(vec![0_u8; 5000])).is_err());
    }
}
