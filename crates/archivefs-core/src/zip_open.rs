//! Opening a ZIP without reading all of it.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use zip::ZipArchive;
use zip::read::{ArchiveOffset, Config};
use zip::result::{ZipError, ZipResult};

/// Why [`open_zip`] gave no answer. It says nothing about the ZIP itself.
const UNSEARCHED: &str = "its directory could not be found near its end, and it is on storage \
     where a whole file is not read just to check it; it is read when the game is played";

/// Opens a ZIP for a routine check (listing, inspection, matching).
///
/// `ZipArchive::new` looks for the directory by scanning from the start of
/// the file in case something was prepended, so it reads the whole file: a
/// full download for a game on remote storage. When the last end record says,
/// without any ambiguity, exactly where the directory is, it is read from
/// there. Any other ZIP (a prefix, trailing bytes, a joined file, a damaged
/// end) is left to the library's own search, except on storage with no
/// identity of its own (FUSE, mergerfs, network). There the directory is only
/// looked for where the end record leads, reading a bounded amount; when that
/// finds nothing the answer is [`is_unsearched`], not "invalid".
pub fn open_zip(file: File) -> ZipResult<ZipArchive<File>> {
    open_zip_within(file, CHECK_BUDGET)
}

/// [`open_zip`] for a caller that has already checked the directory and knows
/// its size: that much may be read on storage with no identity.
pub(crate) fn open_zip_within(file: File, budget: u64) -> ZipResult<ZipArchive<File>> {
    let search = !no_identity(&file);
    open(file, search, budget.max(CHECK_BUDGET))
}

/// Opens a ZIP the person asked to use (a launch, an extraction): always with
/// the library's own search to fall back on.
pub fn open_zip_for_use(file: File) -> ZipResult<ZipArchive<File>> {
    open(file, true, CHECK_BUDGET)
}

/// Whether `error` is [`open_zip`] not looking further, rather than a fault.
pub fn is_unsearched(error: &ZipError) -> bool {
    matches!(error, ZipError::InvalidArchive(why) if why == UNSEARCHED)
}

#[cfg(test)]
thread_local! {
    pub(crate) static NO_IDENTITY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the filesystem an open file is on reports no identity, or is a
/// network one (some do report one).
fn no_identity(file: &File) -> bool {
    #[cfg(test)]
    if NO_IDENTITY.with(std::cell::Cell::get) {
        return true;
    }
    use std::os::fd::AsRawFd;
    // SAFETY: zeroed is a valid initial value for this plain C struct.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: zeroed is a valid initial value for this plain C struct.
    let mut kind: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the descriptor is open and both are writable and sized.
    let read = unsafe {
        libc::fstatvfs(file.as_raw_fd(), &mut stats) == 0
            && libc::fstatfs(file.as_raw_fd(), &mut kind) == 0
    };
    !read
        || stats.f_fsid == 0
        || crate::identity_source::hashing::is_network_type(kind.f_type as u32)
}

/// Fails once more than its allowance has been read.
struct Budget<R>(R, u64);

impl<R: Read> Read for Budget<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.0.read(buffer)?;
        self.1 = self
            .1
            .checked_sub(read as u64)
            .ok_or_else(|| std::io::Error::other(UNSEARCHED))?;
        Ok(read)
    }
}

impl<R: Seek> Seek for Budget<R> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(to)
    }
}

/// What a routine check may read to find and parse one directory.
const CHECK_BUDGET: u64 = 8 * 1024 * 1024;

fn open<R: Read + Seek>(mut reader: R, search: bool, budget: u64) -> ZipResult<ZipArchive<R>> {
    let at = |offset| Config {
        archive_offset: ArchiveOffset::Known(offset),
    };
    if search {
        if directory_is_exact(&mut reader).unwrap_or(false)
            && ZipArchive::with_config(at(0), &mut reader).is_ok()
        {
            return ZipArchive::with_config(at(0), reader);
        }
        return ZipArchive::new(reader);
    }
    // The stated place first, then the place left by prepended bytes: the
    // order in which the library's own search would meet them.
    let mut offsets = vec![0];
    offsets.extend(prepended_length(&mut reader).unwrap_or(None));
    for offset in offsets {
        if ZipArchive::with_config(at(offset), Budget(&mut reader, budget)).is_ok() {
            return ZipArchive::with_config(at(offset), reader);
        }
    }
    Err(ZipError::InvalidArchive(UNSEARCHED.into()))
}

/// How many bytes stand before the ZIP, going by its last end record: the
/// directory ends where that record starts, so it starts that much later than
/// the record says.
fn prepended_length<R: Read + Seek>(reader: &mut R) -> std::io::Result<Option<u64>> {
    let (start, tail) = tail_of(reader)?;
    Ok((|| {
        let at = tail.windows(4).rposition(|bytes| bytes == b"PK\x05\x06")?;
        let record = tail.get(at..)?;
        let end = u32_at(record, 12)?.checked_add(u32_at(record, 16)?)?;
        (start + at as u64).checked_sub(end).filter(|n| *n > 0)
    })())
}

/// The end of the file, as much as can hold an end record, and where it starts.
fn tail_of<R: Read + Seek>(reader: &mut R) -> std::io::Result<(u64, Vec<u8>)> {
    const LONGEST: u64 = 22 + 0xFFFF;
    let length = reader.seek(SeekFrom::End(0))?;
    let start = length.saturating_sub(LONGEST);
    reader.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    reader.take(LONGEST).read_to_end(&mut tail)?;
    Ok((start, tail))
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
    let (start, tail) = tail_of(reader)?;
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
pub(crate) mod tests {
    use super::{open_zip, open_zip_for_use};

    fn open<R: Read + Seek>(reader: R, search: bool) -> zip::result::ZipResult<zip::ZipArchive<R>> {
        super::open(reader, search, super::CHECK_BUDGET)
    }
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

    /// The same ZIP with something between its directory and its end record.
    pub(crate) fn gapped(mut bytes: Vec<u8>) -> Vec<u8> {
        let end = bytes.split_off(bytes.len() - 22);
        bytes.extend([0_u8; 300]);
        bytes.extend(end);
        bytes
    }

    /// Valid ZIPs that are not laid out plainly.
    fn odd() -> Vec<(&'static str, Vec<u8>)> {
        let mut prefixed = vec![0x55_u8; 5000];
        prefixed.extend(zip());
        let mut trailing = zip();
        trailing.extend([0_u8; 9]);
        let gapped = gapped(zip());
        vec![
            ("prefixed", prefixed),
            ("trailing", trailing),
            ("gapped", gapped),
        ]
    }

    /// Remote storage: a routine check opens odd valid ZIPs from their end,
    /// with the same answer as the library's search, and never reads on.
    #[test]
    fn odd_valid_zips_are_checked_from_remote_storage_with_bounded_reads() {
        for (name, bytes) in odd() {
            let mut read = 0;
            let archive = open(Counting(Cursor::new(bytes.clone()), &mut read), false)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            drop(archive);
            assert!(read < 600 * 1024, "{name}: {read} bytes");
            let body = |mut archive: zip::ZipArchive<Cursor<Vec<u8>>>| {
                let mut body = Vec::new();
                archive.by_index(1).unwrap().read_to_end(&mut body).unwrap();
                body
            };
            assert_eq!(
                body(open(Cursor::new(bytes.clone()), false).unwrap()),
                body(zip::ZipArchive::new(Cursor::new(bytes)).unwrap()),
                "{name}"
            );
        }
    }

    /// What cannot be found near the end is unknown, not invalid, and is not
    /// read whole to find out; using the ZIP still refuses what is damaged.
    #[test]
    fn a_routine_check_never_reads_a_whole_zip_from_remote_storage() {
        let mut cut = zip();
        cut.truncate(cut.len() - 5);
        let mut far = zip();
        far.extend(vec![0_u8; 40 << 20]);
        let blank = vec![1_u8; 40 << 20];
        // Valid, but only a search of the whole file finds its directory.
        let mut both = vec![0x55_u8; 40 << 20];
        both.extend(zip());
        let both = gapped(both);
        for (name, bytes, usable) in [
            ("cut", cut, false),
            // Too far from its end for the library, too.
            ("far", far, false),
            ("both", both, true),
            ("blank", blank, false),
        ] {
            let length = bytes.len() as u64;
            let mut read = 0;
            let error = open(Counting(Cursor::new(bytes.clone()), &mut read), false)
                .err()
                .unwrap_or_else(|| panic!("{name} opened"));
            assert!(super::is_unsearched(&error), "{name}: {error}");
            assert!(
                read < 2 * super::CHECK_BUDGET + (1 << 20),
                "{name}: {read} of {length} bytes"
            );
            assert_eq!(open(Cursor::new(bytes), true).is_ok(), usable, "{name}");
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

    fn cartridge(before: usize, after: usize) -> Vec<u8> {
        let mut bytes = vec![0x55_u8; before];
        bytes.extend(crate::synthetic_media::stored_zip(&[(
            "game.sfc",
            &[7_u8; 4096],
        )]));
        bytes.extend(vec![0_u8; after]);
        bytes
    }

    /// Ordinary, odd and damaged cartridge ZIPs in `folder`, which reports no
    /// identity: which may be asked for, and what a launch makes of each.
    fn play_from(folder: &std::path::Path, write: &dyn Fn(&str, &[u8])) {
        use crate::zip_cartridge_stage::{
            stage_zip_cartridge_for_launch, zip_cartridge_may_fit, zip_cartridge_member_fits,
        };
        // Other tests count the staged folders.
        let _serial = crate::launch::execution::tests::staging_serial();
        let mut damaged = cartridge(0, 0);
        damaged[60] ^= 0xFF;
        let mut cut = cartridge(0, 0);
        cut.truncate(cut.len() - 9);
        for (name, bytes, fits, plays) in [
            ("ordinary.zip", cartridge(0, 0), Some(true), true),
            ("prefixed.zip", cartridge(5000, 0), Some(true), true),
            ("trailing.zip", cartridge(0, 9), Some(true), true),
            // Found only by searching all of it: unknown until it is played.
            ("both.zip", gapped(cartridge(5000, 0)), None, true),
            ("far.zip", cartridge(0, 1 << 20), None, false),
            // Its directory is fine; its game is not.
            ("damaged.zip", damaged, Some(true), false),
            ("cut.zip", cut, None, false),
        ] {
            write(name, &bytes);
            let path = folder.join(name);
            assert_eq!(zip_cartridge_member_fits(&path, "SNES"), fits, "{name}");
            assert!(zip_cartridge_may_fit(&path, "SNES"), "{name}");
            // A system it is not for is still refused whenever it was read.
            if fits.is_some() {
                assert!(!zip_cartridge_may_fit(&path, "Atari2600"), "{name}");
            }
            match stage_zip_cartridge_for_launch(&path, "SNES") {
                Ok(staged) => {
                    assert!(plays, "{name} was staged");
                    let game = std::fs::read(staged.path()).unwrap();
                    assert!(game == [7_u8; 4096], "{name}");
                }
                Err(error) => assert!(!plays, "{name}: {error:?}"),
            }
            assert!(std::fs::read(&path).unwrap() == bytes, "{name} changed");
        }
    }

    #[test]
    fn odd_cartridge_zips_stay_playable_where_storage_has_no_identity() {
        let folder = tempfile::tempdir().unwrap();
        super::NO_IDENTITY.with(|set| set.set(true));
        play_from(folder.path(), &|name, bytes| {
            std::fs::write(folder.path().join(name), bytes).unwrap()
        });
        super::NO_IDENTITY.with(|set| set.set(false));
    }

    /// The same on a real local mergerfs mount (skipped without mergerfs).
    #[test]
    fn odd_cartridge_zips_stay_playable_on_mergerfs() {
        use std::process::Command;
        let folder = tempfile::tempdir().unwrap();
        let (branch, mount) = (folder.path().join("branch"), folder.path().join("mount"));
        std::fs::create_dir_all(&branch).unwrap();
        std::fs::create_dir_all(&mount).unwrap();
        let mounted = Command::new("mergerfs")
            .args(["-o", "ro"])
            .args([&branch, &mount])
            .status();
        if !mounted.is_ok_and(|status| status.success()) {
            println!("skipped: no mergerfs here");
            return;
        }
        struct Unmount(std::path::PathBuf);
        impl Drop for Unmount {
            fn drop(&mut self) {
                let _ = Command::new("fusermount").arg("-u").arg(&self.0).status();
            }
        }
        let _unmount = Unmount(mount.clone());
        std::fs::write(branch.join("probe"), b"x").unwrap();
        assert!(super::no_identity(
            &std::fs::File::open(mount.join("probe")).unwrap()
        ));
        play_from(&mount, &|name, bytes| {
            std::fs::write(branch.join(name), bytes).unwrap()
        });
        println!("played from mergerfs");
    }
}
