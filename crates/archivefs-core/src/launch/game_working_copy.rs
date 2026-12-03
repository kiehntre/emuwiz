//! Persistent private copies of games whose emulator saves beside or inside
//! the game file.
//!
//! RetroArch's MSX core keeps a cartridge's battery save as `<rom>.sav` next
//! to the ROM, and VICE can write an EasyFlash cartridge's saves into the
//! `.crt`. A cartridge taken out of a ZIP runs from a temporary folder, where
//! those saves would be lost, so the emulator is handed a copy kept in
//! EmuWiz's data folder instead:
//!
//! `<data>/game-working/<sha256 prefix of the game>/<file name>`
//!
//! It is the route Amiga hard-disk games use ([`super::amiga_hdf_working_copy`]):
//! made after every launch check, created once, never overwritten, never
//! pruned, and reused so saves survive. The archive is never written.
//!
//! Not covered: a loose cartridge (a C64 `.crt` among them) and a loose X68000
//! hard-disk image (`.hdf`) are started from the original, unprotected.
//!
//! A floppy game saves into its disks, so its whole set is kept the same way,
//! whether it came out of an archive or is a loose disk:
//!
//! `<data>/game-working/<sha256 prefix of the set>/{01,02,...}/<prefix>/<disk>`
//!
//! with the playlist that names them and a receipt ([`SetReceipt`]) other
//! parts of EmuWiz can find saves by: a disk whose digest differs from its
//! pristine one has been written to.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::amiga_hdf_working_copy::{
    ensure_private_dir, redirect_arguments, small_working_copy_for,
};
use crate::emulator_environment::retroarch::ProfileRef;
use crate::floppy_set_stage;

/// Folder name under the EmuWiz data directory.
pub const WORKING_COPY_DIR: &str = "game-working";

/// Whether this launch runs from a persistent copy: a cartridge taken out of
/// an archive (a loose one may already have saves beside it), and every
/// floppy, loose ones too, since the emulator writes into the disk itself.
pub fn applies(platform_id: &str, content: &Path) -> bool {
    let staged = crate::zip_cartridge_stage::is_staged_copy(content);
    if let Some(formats) = floppy_set_stage::formats(platform_id) {
        return staged
            || content
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| formats.iter().any(|f| f.eq_ignore_ascii_case(e)));
    }
    staged && crate::zip_cartridge_stage::computer_cartridge_formats(platform_id).is_some()
}

/// Where the copies are kept.
pub fn root() -> Result<PathBuf, String> {
    Ok(crate::app_dirs::data_dir()
        .map_err(|error| format!("EmuWiz data folder unavailable: {error}"))?
        .join(WORKING_COPY_DIR))
}

/// Makes the copy when there is none yet and points the command at it.
pub(crate) fn redirect_for_launch(
    platform_id: &str,
    content: &Path,
    profile: &ProfileRef,
    arguments: &mut [OsString],
) -> Result<(), String> {
    if !applies(platform_id, content) {
        return Ok(());
    }
    let root = root()?;
    if floppy_set_stage::formats(platform_id).is_some() {
        let started = redirect_set_into(&root, platform_id, content, arguments)?;
        if platform_id == floppy_set_stage::PC_8801 {
            super::pc8801_disk_saves::keep_writes_to(&started, profile)?;
        }
        return Ok(());
    }
    redirect_into(&root, content, arguments)
}

/// Name of the receipt in a set's folder.
pub const SET_RECEIPT: &str = "emuwiz-working-set.json";
/// Name of the note staging leaves beside the disks it extracted.
const SOURCE_NOTE: &str = ".emuwiz-source.json";
/// The name of the blank disk a one-disk game gets in its second drive.
const BLANK_DISK: &str = "Blank disk for saves.hdm";
/// 77 cylinders, 2 heads, 8 sectors of 1024 bytes.
const BLANK_DISK_BYTES: usize = 77 * 2 * 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SourceNote {
    system: String,
    source_path: PathBuf,
    source_size: u64,
}

/// One disk of a kept set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetDisk {
    /// The name the disk has in the archive.
    pub name: String,
    /// Where it is, relative to the set's folder.
    pub path: PathBuf,
    /// Its SHA-256 as it came out of the archive.
    pub pristine_sha256: String,
    /// Added by EmuWiz; not part of the game.
    pub blank: bool,
}

/// What a kept set is, written once beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetReceipt {
    pub format_version: u32,
    pub system: String,
    pub emulator: String,
    /// The archive the set was first made from.
    pub source_path: PathBuf,
    pub source_size: u64,
    /// SHA-256 over the disks' names and digests, in order.
    pub set_sha256: String,
    /// In drive order.
    pub disks: Vec<SetDisk>,
    pub created_unix: u64,
}

/// Records, for [`redirect_for_launch`], which archive a staged set is from.
pub(crate) fn note_source(folder: &Path, source: &Path, system: &str) -> Result<(), String> {
    let note = SourceNote {
        system: system.to_string(),
        source_path: source.to_path_buf(),
        source_size: std::fs::metadata(source)
            .map_err(|e| format!("cannot inspect the archive: {e}"))?
            .len(),
    };
    let text = serde_json::to_string(&note).map_err(|e| e.to_string())?;
    create_new(&folder.join(SOURCE_NOTE), text.as_bytes())
        .map_err(|e| format!("cannot describe the staged disks: {e}"))
}

fn create_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn whole(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile, String> {
    let folder = path.parent().ok_or("no folder")?;
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    Ok(file)
}

/// Replaces `path` whole, so a crash never leaves half a file.
fn replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let file = whole(path, bytes)?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

/// [`replace`] for other launch modules.
pub(super) fn replace_whole(path: &Path, bytes: &[u8]) -> Result<(), String> {
    replace(path, bytes)
}

/// [`replace`] for a file that must not be there yet.
pub(super) fn create_whole(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let file = whole(path, bytes)?;
    file.persist_noclobber(path).map_err(|e| e.to_string())?;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Keeps the staged set `content` belongs to and points the command at it.
fn redirect_set_into(
    root: &Path,
    platform_id: &str,
    content: &Path,
    arguments: &mut [OsString],
) -> Result<PathBuf, String> {
    let folder = content.parent().ok_or("the disk has no folder")?;
    let staged_set = crate::zip_cartridge_stage::is_staged_copy(content);
    let note: SourceNote = if staged_set {
        std::fs::read(folder.join(SOURCE_NOTE))
            .map_err(|e| format!("the staged disks are not described: {e}"))
            .and_then(|text| serde_json::from_slice(&text).map_err(|e| e.to_string()))?
    } else {
        SourceNote {
            system: platform_id.to_string(),
            source_path: content.to_path_buf(),
            source_size: std::fs::metadata(content)
                .map_err(|e| format!("cannot inspect the disk: {e}"))?
                .len(),
        }
    };
    if note.source_size == 0
        || (!staged_set && note.source_size > crate::zip_floppy_set::MAX_FLOPPY_DISK_BYTES)
    {
        return Err("the disk is empty or too large".into());
    }
    let playlist = content.with_extension("m3u");
    // Staging wrote the playlist itself: plain file names, one per line. A
    // playlist beside a loose disk is somebody else's and is not read.
    let found = if staged_set {
        std::fs::read_to_string(&playlist)
    } else {
        Err(std::io::ErrorKind::NotFound.into())
    };
    let (loaded, names) = match found {
        Ok(text) => (
            playlist.as_path(),
            text.lines().map(str::to_string).collect::<Vec<_>>(),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let name = content
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("the disk has no name")?;
            (content, vec![name.to_string()])
        }
        Err(e) => return Err(format!("cannot read the disk list: {e}")),
    };
    let mut staged: Vec<(String, PathBuf, String, bool)> = Vec::new();
    let mut whole = Sha256::new();
    for name in names {
        let path = folder.join(&name);
        let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {name}: {e}"))?;
        let digest = hex(&Sha256::digest(&bytes));
        whole.update(name.as_bytes());
        whole.update([0]);
        whole.update(digest.as_bytes());
        staged.push((name, path, digest, false));
    }
    let set_sha256 = hex(&whole.finalize());
    // PX68k remembers what was in each drive and puts it back, so a game with
    // one disk would find the last game's disk in the second drive and could
    // save onto it. It gets a blank disk of its own there instead.
    let spare = tempfile::tempdir().map_err(|e| format!("no temporary folder: {e}"))?;
    if staged.len() == 1 && note.system == floppy_set_stage::X68000 {
        let path = spare.path().join(BLANK_DISK);
        let bytes = vec![0xE5u8; BLANK_DISK_BYTES];
        create_new(&path, &bytes).map_err(|e| format!("cannot make a blank disk: {e}"))?;
        staged.push((
            BLANK_DISK.to_string(),
            path,
            hex(&Sha256::digest(&bytes)),
            true,
        ));
    }
    let (set, disks) = keep_set(root, note, "RetroArch", staged, set_sha256)?;
    // A PC-8801 game always starts from the set's own folder, which is what
    // its disk writes are turned on for.
    let started = if disks.len() == 1 && platform_id != floppy_set_stage::PC_8801 {
        set.join(&disks[0].path)
    } else {
        let name = playlist.file_name().ok_or("the disk has no name")?;
        let path = set.join(name);
        replace(&path, list_of(&disks)?.as_bytes())
            .map_err(|e| format!("cannot write the disk list: {e}"))?;
        path
    };
    redirect_arguments(arguments, loaded, &started)?;
    Ok(started)
}

fn list_of(disks: &[SetDisk]) -> Result<String, String> {
    let mut list = String::new();
    for disk in disks {
        list.push_str(disk.path.to_str().ok_or("a disk name is not valid text")?);
        list.push('\n');
    }
    Ok(list)
}

/// Keeps a staged set, boot disk first, for `emulator` and returns the kept
/// disks in the same order. The same disks always get the same folder, so an
/// emulator that remembers where a disk was (an FS-UAE save state names its
/// disks' paths) finds it again after a restart; different sets never share
/// one. The source archive is never written.
pub(crate) fn keep_staged_disks(
    system: &str,
    emulator: &str,
    source: &Path,
    disks: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    keep_disks_in(&root()?, system, emulator, source, disks)
}

pub(crate) fn keep_disks_in(
    root: &Path,
    system: &str,
    emulator: &str,
    source: &Path,
    disks: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    let note = SourceNote {
        system: system.to_string(),
        source_path: source.to_path_buf(),
        source_size: std::fs::metadata(source)
            .map_err(|e| format!("cannot inspect the archive: {e}"))?
            .len(),
    };
    let mut staged = Vec::with_capacity(disks.len());
    let mut whole = Sha256::new();
    for path in disks {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("the disk has no name")?
            .to_string();
        let bytes = std::fs::read(path).map_err(|e| format!("cannot read {name}: {e}"))?;
        let digest = hex(&Sha256::digest(&bytes));
        whole.update(name.as_bytes());
        whole.update([0]);
        whole.update(digest.as_bytes());
        staged.push((name, path.clone(), digest, false));
    }
    if staged.is_empty() {
        return Err("there are no disks to keep".into());
    }
    let (set, kept) = keep_set(root, note, emulator, staged, hex(&whole.finalize()))?;
    Ok(kept.iter().map(|disk| set.join(&disk.path)).collect())
}

/// Copies each disk into the set's folder once (never over an existing copy)
/// and writes the set's receipt the first time.
fn keep_set(
    root: &Path,
    note: SourceNote,
    emulator: &str,
    staged: Vec<(String, PathBuf, String, bool)>,
    set_sha256: String,
) -> Result<(PathBuf, Vec<SetDisk>), String> {
    ensure_private_dir(root)?;
    let set = root.join(&set_sha256[..24]);
    ensure_private_dir(&set)?;
    let mut disks = Vec::new();
    for (at, (name, path, digest, blank)) in staged.into_iter().enumerate() {
        // A folder per disk: two equal disks must stay two disks.
        let kept = small_working_copy_for(&path, &set.join(format!("{:02}", at + 1)))?;
        let relative = kept
            .strip_prefix(&set)
            .map_err(|e| e.to_string())?
            .to_path_buf();
        disks.push(SetDisk {
            name,
            path: relative,
            pristine_sha256: digest,
            blank,
        });
    }
    let receipt = set.join(SET_RECEIPT);
    if std::fs::symlink_metadata(&receipt).is_err() {
        let value = SetReceipt {
            format_version: 1,
            system: note.system,
            emulator: emulator.into(),
            source_path: note.source_path,
            source_size: note.source_size,
            set_sha256,
            disks: disks.clone(),
            created_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        let text = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        replace(&receipt, &text).map_err(|e| format!("cannot write the receipt: {e}"))?;
    }
    Ok((set, disks))
}

fn redirect_into(root: &Path, content: &Path, arguments: &mut [OsString]) -> Result<(), String> {
    let copy = small_working_copy_for(content, root)?;
    redirect_arguments(arguments, content, &copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::execution::tests::staging_serial;
    use crate::zip_cartridge_stage::{stage_zip_cartridge_for_launch, zip_cartridge_member_fits};
    use std::fs;
    use std::io::Write;

    fn zip(dir: &Path, name: &str, members: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join(name);
        let mut writer = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        for (member, bytes) in members {
            writer
                .start_file(*member, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
        path
    }

    fn crt(signature: &[u8; 16]) -> Vec<u8> {
        let mut bytes = signature.to_vec();
        bytes.resize(16_464, 0);
        bytes
    }

    #[test]
    fn a_save_beside_a_zipped_msx_cartridge_survives_the_next_launch() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = zip(
            dir.path(),
            "Game.zip",
            &[("Game (Japan).rom", &[0x41; 4096])],
        );
        let before = fs::read(&source).unwrap();
        let play = || {
            let staged = stage_zip_cartridge_for_launch(&source, "MSX").unwrap();
            assert!(applies("MSX", staged.path()));
            let mut arguments = vec!["-L".into(), staged.path().as_os_str().to_owned()];
            redirect_into(&root, staged.path(), &mut arguments).unwrap();
            PathBuf::from(arguments[1].clone())
        };
        let first = play();
        assert!(first.starts_with(&root));
        assert_eq!(fs::read(&first).unwrap(), [0x41; 4096]);
        fs::write(first.with_extension("sav"), b"progress").unwrap();
        // The temporary folder is gone by now; the copy and its save are not.
        let second = play();
        assert_eq!(second, first);
        assert_eq!(fs::read(second.with_extension("sav")).unwrap(), b"progress");
        assert_eq!(fs::read(&source).unwrap(), before);
    }

    #[test]
    fn a_save_written_into_the_game_file_is_never_overwritten() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = zip(
            dir.path(),
            "Game.zip",
            &[("Game.crt", &crt(b"C64 CARTRIDGE   "))],
        );
        let play = || {
            let staged = stage_zip_cartridge_for_launch(&source, "Commodore 64").unwrap();
            let mut arguments = vec![staged.path().as_os_str().to_owned()];
            redirect_into(&root, staged.path(), &mut arguments).unwrap();
            PathBuf::from(arguments[0].clone())
        };
        let copy = play();
        fs::write(&copy, b"cartridge with a save in its flash").unwrap();
        assert_eq!(
            fs::read(play()).unwrap(),
            b"cartridge with a save in its flash"
        );
    }

    /// FS-UAE's save states name their disks' paths: the same disks, staged
    /// again into a new temporary folder, are kept at the same paths, and a
    /// different set never shares them.
    #[test]
    fn the_same_disks_are_always_kept_at_the_same_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = dir.path().join("Game.zip");
        fs::write(&source, b"zip").unwrap();
        let stage = |folder: &str, disks: &[(&str, &[u8])]| {
            let at = dir.path().join(folder);
            fs::create_dir_all(&at).unwrap();
            disks
                .iter()
                .map(|(name, bytes)| {
                    fs::write(at.join(name), bytes).unwrap();
                    at.join(name)
                })
                .collect::<Vec<_>>()
        };
        let set = [("Disk 1.ipf", &b"one"[..]), ("Disk 2.ipf", &b"two"[..])];
        let first = keep_disks_in(&root, "Amiga", "FS-UAE", &source, &stage("a", &set)).unwrap();
        let again = keep_disks_in(&root, "Amiga", "FS-UAE", &source, &stage("b", &set)).unwrap();
        assert_eq!(first, again);
        assert!(first.iter().all(|disk| disk.starts_with(&root)));
        assert_eq!(fs::read(&first[1]).unwrap(), b"two");
        let other = keep_disks_in(
            &root,
            "Amiga",
            "FS-UAE",
            &source,
            &stage("c", &[("Disk 1.ipf", &b"another game"[..])]),
        )
        .unwrap();
        assert_ne!(other[0].parent(), first[0].parent());
        assert_eq!(
            fs::read(&first[0]).unwrap(),
            b"one",
            "untouched by another set"
        );
        let receipt: SetReceipt = serde_json::from_slice(
            &fs::read(first[0].ancestors().nth(3).unwrap().join(SET_RECEIPT)).unwrap(),
        )
        .unwrap();
        assert_eq!(receipt.emulator, "FS-UAE");
        assert_eq!(fs::read(&source).unwrap(), b"zip");
    }

    #[test]
    fn only_one_cartridge_of_the_system_is_taken_out() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let good = crt(b"C64 CARTRIDGE   ");
        let fits = |name: &str, members: &[(&str, &[u8])], system: &str| {
            zip_cartridge_member_fits(&zip(dir.path(), name, members), system)
        };
        assert_eq!(fits("a.zip", &[("a.rom", b"x")], "MSX2"), Some(true));
        assert_eq!(fits("b.zip", &[("b.MX1", b"x")], "MSX"), Some(true));
        assert_eq!(
            fits("c.zip", &[("c.crt", &good)], "Commodore 64"),
            Some(true)
        );
        // Disks and tapes are written to; two cartridges are not guessed at.
        assert_eq!(fits("d.zip", &[("d.dsk", b"x")], "MSX"), Some(false));
        assert_eq!(
            fits("e.zip", &[("e.d64", b"x")], "Commodore 64"),
            Some(false)
        );
        assert_eq!(
            fits(
                "f.zip",
                &[("1.crt", &good), ("2.crt", &good)],
                "Commodore 64"
            ),
            Some(false)
        );
        assert_eq!(fits("g.zip", &[("g.rom", b"")], "MSX"), Some(false));
        // A name is not enough for a C64 cartridge.
        for other in [b"VIC20 CARTRIDGE ", b"raw rom dump 16b"] {
            let path = zip(dir.path(), "h.zip", &[("h.crt", &crt(other))]);
            assert!(stage_zip_cartridge_for_launch(&path, "Commodore 64").is_err());
        }
    }

    #[test]
    fn a_loose_game_is_never_redirected() {
        assert!(!applies("MSX", Path::new("/library/msx/Game.rom")));
        assert!(!applies(
            "SNES",
            &std::env::temp_dir().join("emuwiz-zip-rom-x/Game.sfc")
        ));
    }

    fn launch_set(root: &Path, source: &Path) -> PathBuf {
        let staged = stage_zip_cartridge_for_launch(source, "Sharp X68000").unwrap();
        assert!(applies("Sharp X68000", staged.path()));
        let loaded = staged.playlist().unwrap_or(staged.path()).to_owned();
        let mut arguments = vec![loaded.into_os_string()];
        redirect_set_into(root, "Sharp X68000", staged.path(), &mut arguments).unwrap();
        PathBuf::from(arguments[0].clone())
    }

    fn listed(playlist: &Path) -> Vec<PathBuf> {
        fs::read_to_string(playlist)
            .unwrap()
            .lines()
            .map(|line| playlist.parent().unwrap().join(line))
            .collect()
    }

    #[test]
    fn a_floppy_set_keeps_its_saves_and_leaves_the_archive_alone() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = zip(
            dir.path(),
            "Ys [FD].zip",
            &[
                ("alts/Ys (Disk B) [Alt 1].hdm", b"spare"),
                ("Ys (Disk B).hdm", b"user"),
                ("Ys (Disk A).hdm", b"boot"),
            ],
        );
        let before = fs::read(&source).unwrap();
        let playlist = launch_set(&root, &source);
        assert_eq!(playlist.extension().unwrap(), "m3u");
        let disks = listed(&playlist);
        assert_eq!(fs::read(&disks[0]).unwrap(), b"boot");
        assert_eq!(fs::read(&disks[1]).unwrap(), b"user");
        fs::write(&disks[1], b"user+save").unwrap();
        // The next session finds the same disks, the save included.
        assert_eq!(launch_set(&root, &source), playlist);
        assert_eq!(listed(&playlist), disks);
        assert_eq!(fs::read(&disks[1]).unwrap(), b"user+save");
        assert_eq!(fs::read(&source).unwrap(), before);

        let receipt: SetReceipt =
            serde_json::from_slice(&fs::read(playlist.with_file_name(SET_RECEIPT)).unwrap())
                .unwrap();
        assert_eq!(receipt.system, "Sharp X68000");
        assert_eq!(receipt.source_path, source);
        let saved: Vec<bool> = receipt
            .disks
            .iter()
            .map(|disk| {
                let now = fs::read(playlist.with_file_name(&disk.path)).unwrap();
                hex(&Sha256::digest(&now)) != disk.pristine_sha256
            })
            .collect();
        assert_eq!(saved, [false, true], "only the written disk has changed");
    }

    #[test]
    fn games_sharing_a_disk_do_not_share_saves() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let one = zip(
            dir.path(),
            "1.zip",
            &[("A (Disk A).hdm", b"a1"), ("A (Disk B).hdm", b"blank")],
        );
        let two = zip(
            dir.path(),
            "2.zip",
            &[("A (Disk A).hdm", b"a2"), ("A (Disk B).hdm", b"blank")],
        );
        let first = listed(&launch_set(&root, &one));
        fs::write(&first[1], b"saved").unwrap();
        let second = listed(&launch_set(&root, &two));
        assert_ne!(first[1], second[1]);
        assert_eq!(fs::read(&second[1]).unwrap(), b"blank");
    }

    #[test]
    fn a_one_disk_game_gets_a_second_disk_of_its_own() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = zip(dir.path(), "Solo.zip", &[("Solo.hdm", b"solo")]);
        let disks = listed(&launch_set(&root, &source));
        assert_eq!(disks.len(), 2);
        assert_eq!(fs::read(&disks[0]).unwrap(), b"solo");
        assert_eq!(fs::metadata(&disks[1]).unwrap().len(), 1_261_568);
        fs::write(&disks[1], b"formatted, with a save").unwrap();
        let again = listed(&launch_set(&root, &source));
        assert_eq!(fs::read(&again[1]).unwrap(), b"formatted, with a save");
    }

    #[test]
    fn a_loose_disk_is_never_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let library = dir.path().join("library");
        fs::create_dir(&library).unwrap();
        for (system, name) in [("NEC PC-8801", "Solo.d88"), ("Sharp X68000", "Solo.hdm")] {
            let disk = library.join(name);
            fs::write(&disk, b"disk").unwrap();
            // Not a playlist EmuWiz made: it must not be followed.
            fs::write(library.join("Solo.m3u"), "Other.d88\n").unwrap();
            assert!(applies(system, &disk));
            let mut arguments = vec![disk.clone().into_os_string()];
            redirect_set_into(&root, system, &disk, &mut arguments).unwrap();
            let started = PathBuf::from(&arguments[0]);
            assert!(started.starts_with(&root), "{}", started.display());
            let copy = if started.extension().unwrap() == "m3u" {
                listed(&started).remove(0)
            } else {
                started
            };
            fs::write(&copy, b"disk+save").unwrap();
            assert_eq!(fs::read(&disk).unwrap(), b"disk");
        }
        assert_eq!(fs::read_dir(&library).unwrap().count(), 3);
        // A command that names anything else is refused, not started as it is.
        let disk = library.join("Solo.d88");
        let mut other = vec![OsString::from("/library/Other.m3u")];
        assert!(redirect_set_into(&root, "NEC PC-8801", &disk, &mut other).is_err());
    }

    #[test]
    fn a_7z_floppy_set_is_kept_like_a_zipped_one() {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        if !crate::archive_mount_stage::tests::tools_available() {
            return;
        }
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = dir.path().join("Ys [FD].7z");
        let mut writer = ArchiveWriter::create(&source).unwrap();
        for (name, bytes) in [
            ("alts/Ys (Disk A) [Alt 1].d88", "spare"),
            ("Ys (Disk A).d88", "boot"),
            ("Ys (User disk).d88", "user"),
        ] {
            writer
                .push_archive_entry(ArchiveEntry::new_file(name), Some(bytes.as_bytes()))
                .unwrap();
        }
        writer.finish().unwrap();
        let before = fs::read(&source).unwrap();
        // This writer packs the directory of several files, as 7-Zip does: no
        // answer, which Play may still be offered on.
        let fits = |path: &Path| zip_cartridge_member_fits(path, "NEC PC-8801");
        assert_eq!(fits(&source), None);
        assert!(crate::zip_cartridge_stage::zip_cartridge_may_fit(
            &source,
            "NEC PC-8801"
        ));
        assert_eq!(zip_cartridge_member_fits(&source, "Sharp X68000"), None);
        // One whose directory can be read is answered.
        for (name, answer) in [("Solo.d88", true), ("Solo.txt", false)] {
            let path = dir.path().join(format!("{name}.7z"));
            let mut writer = ArchiveWriter::create(&path).unwrap();
            writer
                .push_archive_entry(ArchiveEntry::new_file(name), Some(&b"solo"[..]))
                .unwrap();
            writer.finish().unwrap();
            assert_eq!(fits(&path), Some(answer), "{name}");
        }
        let play = || {
            let staged = stage_zip_cartridge_for_launch(&source, "NEC PC-8801").unwrap();
            let loaded = staged.playlist().unwrap().to_owned();
            let mut arguments = vec![loaded.into_os_string()];
            redirect_set_into(&root, "NEC PC-8801", staged.path(), &mut arguments).unwrap();
            listed(Path::new(&arguments[0]))
        };
        let disks = play();
        assert_eq!(fs::read(&disks[0]).unwrap(), b"boot");
        assert_eq!(fs::read(&disks[1]).unwrap(), b"user");
        assert_eq!(disks.len(), 2);
        fs::write(&disks[1], b"user+save").unwrap();
        assert_eq!(play(), disks);
        assert_eq!(fs::read(&disks[1]).unwrap(), b"user+save");
        assert_eq!(fs::read(&source).unwrap(), before);
    }
}
