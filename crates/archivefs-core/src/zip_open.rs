//! Opening a ZIP without reading all of it.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use zip::ZipArchive;
use zip::read::{ArchiveOffset, Config};
use zip::result::{ZipError, ZipResult};

/// Opens a ZIP for a routine check (listing, inspection, matching).
///
/// `ZipArchive::new` looks for the directory by scanning from the start of
/// the file in case something was prepended, so it reads the whole file: a
/// full download for a game on remote storage. When the last end record says,
/// without any ambiguity, exactly where the directory is, it is read from
/// there. Anything else (a prefix, a joined file, a signature in a comment, a
/// damaged end) is left to the library's own search, except on storage with no
/// identity of its own (FUSE, network), where a routine check must not read a
/// whole file nobody asked for and the ZIP is refused instead.
pub fn open_zip(file: File) -> ZipResult<ZipArchive<File>> {
    let search = !no_identity(&file);
    open(file, search)
}

/// Opens a ZIP the person asked to use (a launch, an extraction): always with
/// the library's own search to fall back on.
pub fn open_zip_for_use(file: File) -> ZipResult<ZipArchive<File>> {
    open(file, true)
}

/// Whether the filesystem an open file is on reports no identity.
fn no_identity(file: &File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: zeroed is a valid initial value for this plain C struct.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: the descriptor is open and `stats` is writable and sized.
    unsafe { libc::fstatvfs(file.as_raw_fd(), &mut stats) != 0 || stats.f_fsid == 0 }
}

fn open<R: Read + Seek>(mut reader: R, search: bool) -> ZipResult<ZipArchive<R>> {
    if directory_is_exact(&mut reader).unwrap_or(false) {
        let config = Config {
            archive_offset: ArchiveOffset::Known(0),
        };
        if ZipArchive::with_config(config, &mut reader).is_ok() {
            return ZipArchive::with_config(config, reader);
        }
    }
    if search {
        ZipArchive::new(reader)
    } else {
        Err(ZipError::InvalidArchive(
            "this ZIP's directory is not where its end record says, and it is on storage where it is not searched for".into(),
        ))
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u16::from_le_bytes(
        bytes.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_le_bytes(
        bytes.get(at..at + 4)?.try_into().ok()?,
    )))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// Whether the last end-record signature in the file is a one-disk record that
/// ends the file and whose directory ends exactly where the record (or, for a
/// large ZIP, the ZIP64 record before it) starts.
fn directory_is_exact<R: Read + Seek>(reader: &mut R) -> std::io::Result<bool> {
    const RECORD: u64 = 22;
    const LOCATOR: u64 = 20;
    const RECORD64: u64 = 56;
    const LONGEST: u64 = RECORD + 0xFFFF;
    let length = reader.seek(SeekFrom::End(0))?;
    let start = length.saturating_sub(LONGEST);
    reader.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    reader.take(LONGEST).read_to_end(&mut tail)?;
    let exact = || -> Option<bool> {
        let at = tail.windows(4).rposition(|bytes| bytes == b"PK\x05\x06")?;
        let record = tail.get(at..)?;
        if record.len() as u64 != RECORD + u16_at(record, 20)? {
            return Some(false);
        }
        let entries = u16_at(record, 10)?;
        let (size, offset) = (u32_at(record, 12)?, u32_at(record, 16)?);
        let plain = entries != 0xFFFF && size != 0xFFFF_FFFF && offset != 0xFFFF_FFFF;
        if u16_at(record, 4)? != 0 && plain || u16_at(record, 8)? != entries {
            return Some(false);
        }
        let record_at = start + at as u64;
        if plain {
            return Some(u16_at(record, 6)? == 0 && size + offset == record_at);
        }
        None
    };
    if let Some(answer) = exact() {
        return Ok(answer);
    }
    // ZIP64: the locator directly before the record names a ZIP64 record
    // that ends where the locator starts.
    let Some(at) = tail.windows(4).rposition(|bytes| bytes == b"PK\x05\x06") else {
        return Ok(false);
    };
    let Some(locator_at) = (start + at as u64).checked_sub(LOCATOR) else {
        return Ok(false);
    };
    let mut locator = [0_u8; LOCATOR as usize];
    reader.seek(SeekFrom::Start(locator_at))?;
    reader.read_exact(&mut locator)?;
    let record_at = u64_at(&locator, 8).unwrap_or(u64::MAX);
    if &locator[..4] != b"PK\x06\x07"
        || u32_at(&locator, 4) != Some(0)
        || u32_at(&locator, 16) != Some(1)
        || record_at.checked_add(RECORD64) != Some(locator_at)
    {
        return Ok(false);
    }
    let mut record = [0_u8; RECORD64 as usize];
    reader.seek(SeekFrom::Start(record_at))?;
    reader.read_exact(&mut record)?;
    let end = u64_at(&record, 40).zip(u64_at(&record, 48));
    Ok(&record[..4] == b"PK\x06\x06"
        && u64_at(&record, 4) == Some(RECORD64 - 12)
        && u32_at(&record, 16) == Some(0)
        && u32_at(&record, 20) == Some(0)
        && u64_at(&record, 24) == u64_at(&record, 32)
        && end.and_then(|(size, offset)| size.checked_add(offset)) == Some(record_at))
}

#[cfg(test)]
mod tests {
    use super::{open, open_zip, open_zip_for_use};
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
        let archive = open(Counting(Cursor::new(zip()), &mut read), false).unwrap();
        assert_eq!(archive.len(), 2);
        drop(archive);
        assert!(read < 300 * 1024, "{read} bytes");
    }

    #[test]
    fn a_zip_with_something_before_it_still_opens() {
        let mut bytes = vec![0x55_u8; 5000];
        bytes.extend(zip());
        let mut archive = open(Cursor::new(bytes), true).unwrap();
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
                names(open(Cursor::new(bytes.clone()), true)),
                names(zip::ZipArchive::new(Cursor::new(bytes)))
            );
        }
    }

    #[test]
    fn something_that_is_no_zip_is_still_refused() {
        assert!(open(Cursor::new(vec![0_u8; 5000]), true).is_err());
    }

    /// The same ZIP with its end written as a ZIP64 end.
    fn zip64() -> Vec<u8> {
        let mut bytes = zip();
        let at = bytes.len() - 22;
        let end = bytes.split_off(at);
        let number = |i: usize| u64::from(u32::from_le_bytes(end[i..i + 4].try_into().unwrap()));
        let (size, offset) = (number(12), number(16));
        bytes.extend(b"PK\x06\x06");
        bytes.extend(44_u64.to_le_bytes());
        bytes.extend([45, 0, 45, 0]);
        bytes.extend([0; 8]);
        bytes.extend(2_u64.to_le_bytes());
        bytes.extend(2_u64.to_le_bytes());
        bytes.extend(size.to_le_bytes());
        bytes.extend(offset.to_le_bytes());
        bytes.extend(b"PK\x06\x07");
        bytes.extend([0; 4]);
        bytes.extend((at as u64).to_le_bytes());
        bytes.extend(1_u32.to_le_bytes());
        bytes.extend(b"PK\x05\x06");
        bytes.extend([0; 4]);
        bytes.extend([0xFF; 12]);
        bytes.extend([0; 2]);
        bytes
    }

    #[test]
    fn a_large_zip64_is_opened_from_its_index_too() {
        let mut read = 0;
        let archive = open(Counting(Cursor::new(zip64()), &mut read), false).unwrap();
        assert_eq!(archive.len(), 2);
        drop(archive);
        assert!(read < 300 * 1024, "{read} bytes");
    }

    /// Remote storage: a routine check reads the end of an odd or damaged
    /// ZIP and stops; a ZIP someone asked to use is searched as always.
    #[test]
    fn a_routine_check_never_reads_a_whole_odd_zip_from_remote_storage() {
        let mut prefixed = vec![0x55_u8; 5000];
        prefixed.extend(zip());
        let mut cut = zip();
        cut.truncate(cut.len() - 5);
        for (bytes, usable) in [(prefixed, true), (cut, false), (vec![1; 4 << 20], false)] {
            let mut read = 0;
            assert!(open(Counting(Cursor::new(bytes.clone()), &mut read), false).is_err());
            assert!(read < 300 * 1024, "{read} bytes");
            assert_eq!(open(Cursor::new(bytes), true).is_ok(), usable);
        }
    }

    #[test]
    fn an_ordinary_file_opens_both_ways() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.zip");
        std::fs::write(&path, zip()).unwrap();
        let file = || std::fs::File::open(&path).unwrap();
        assert_eq!(open_zip(file()).unwrap().len(), 2);
        assert_eq!(open_zip_for_use(file()).unwrap().len(), 2);
    }

    /// Routine readers of the person's own files must not go back to the
    /// library's whole-file search.
    #[test]
    fn routine_readers_use_the_bounded_opener() {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for name in [
            "archive_member_content_evidence.rs",
            "archive_platform_members.rs",
            "dat/archive/zip.rs",
            "folder_platform_check.rs",
            "game_identity.rs",
            "ingestion/container.rs",
            "inspector.rs",
            "launch/unverified_media.rs",
            "launch/vita3k_library.rs",
            "loose_cartridge.rs",
            "manual_document/zip_pages.rs",
            "zip_cartridge_stage.rs",
        ] {
            let text = std::fs::read_to_string(source.join(name)).unwrap();
            assert!(!text.contains("ZipArchive::new(file)"), "{name}");
        }
    }
}
