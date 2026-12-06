//! Adding a downloaded homebrew game to the library, and taking it out again.
//!
//! Games live in one EmuWiz-owned folder (`<data>/homebrew/games/<system>/`)
//! that is registered as an ordinary game folder through the existing
//! add-folder and scan-one-folder operations; no other folder is read or
//! written. An existing file is never replaced. Each import leaves a receipt
//! (what, from where, licence, SHA-256); taking a game out moves the file, only
//! when it is still byte-for-byte the one EmuWiz saved, to
//! `<data>/homebrew/removed/`.
//!
//! The provider's description and pictures are written as an ES-DE style
//! gamelist beside the games, which the existing artwork index already reads
//! by exact path. None of it is game identity.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::homebrew_acquire::{
    ApprovedDownload, MAX_ROM_BYTES, download, picture_extension, saved_picture,
};
use crate::homebrew_artifact::HomebrewProjectId;
use crate::mod_download_transport::{ModDownloadBackend, without_secrets};

const SCAN_TRIGGER: &str = "homebrew-import";
/// One import or removal at a time: they share the receipts and gamelists.
static WRITER: Mutex<()> = Mutex::new(());
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// Whether a release file is a game EmuWiz can check as it is, by its name.
/// Archives such as `game.nes.zip` are not unpacked, so they are not offered.
pub fn direct_rom_file(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    [".nes", ".gb", ".gbc", ".gba"]
        .iter()
        .any(|extension| lower.len() > extension.len() && lower.ends_with(extension))
}

pub fn supported_platform(platform: &str) -> bool {
    matches!(
        platform,
        "Game Boy" | "Game Boy Color" | "Game Boy Advance" | "NES"
    )
}

#[derive(Clone, Debug)]
pub struct HomebrewPaths {
    root: PathBuf,
}

impl HomebrewPaths {
    pub fn default_location() -> Result<Self, String> {
        crate::app_dirs::data_dir()
            .map(|data| Self::under(&data))
            .map_err(|e| e.to_string())
    }
    pub fn under(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("homebrew"),
        }
    }
    pub fn games(&self) -> PathBuf {
        self.root.join("games")
    }
    pub fn media(&self) -> PathBuf {
        self.root.join("media")
    }
    pub fn pictures(&self) -> PathBuf {
        self.root.join("pictures")
    }
    pub fn removed(&self) -> PathBuf {
        self.root.join("removed")
    }
    pub fn hub_catalogue(&self) -> PathBuf {
        self.root.join("homebrew-hub.json")
    }
    fn downloads(&self) -> PathBuf {
        self.root.join("downloads")
    }
    fn receipts(&self) -> PathBuf {
        self.root.join("receipts.json")
    }
    /// The same location with every link resolved: a game folder may not be
    /// reached through a symlink.
    fn prepared(&self) -> Result<Self, String> {
        fs::create_dir_all(&self.root).map_err(|e| format!("Could not make the folder: {e}"))?;
        fs::canonicalize(&self.root)
            .map(|root| Self { root })
            .map_err(|e| format!("Could not open the folder: {e}"))
    }
}

/// Where an import reads its settings and library from.
#[derive(Clone, Debug)]
pub struct LibraryTarget {
    pub config: PathBuf,
    pub database: PathBuf,
}

impl LibraryTarget {
    pub fn default_location() -> Result<Self, String> {
        Ok(Self {
            config: crate::default_config_path().map_err(|e| e.to_string())?,
            database: crate::default_database_path().map_err(|e| e.to_string())?,
        })
    }
}

/// What a provider said about the title; shown, never trusted as identity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportDetails {
    pub title: String,
    pub developer: Option<String>,
    pub description: Option<String>,
    pub released: Option<String>,
    pub picture_urls: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub project: HomebrewProjectId,
    pub file: String,
    pub title: String,
    pub system: String,
    pub path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
    pub source_url: String,
    /// The site that sent the file. Its address is not kept: it may be a
    /// temporary one that grants access.
    pub served_by: String,
    pub page: String,
    pub licence: String,
    pub licence_basis: String,
    /// The developer's page that shows the offer.
    pub evidence: String,
    pub downloaded_at_unix: u64,
    #[serde(default)]
    pub developer: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub released: Option<String>,
    /// Where the file went when the person took the game out.
    #[serde(default)]
    pub removed_to: Option<PathBuf>,
    /// Set while the file is being moved to `removed_to`; a stop part way is
    /// finished or undone the next time the receipts are read.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removing: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Receipts {
    receipts: Vec<Receipt>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Imported {
    pub receipt: Receipt,
    /// The artwork folder to register with the artwork index.
    pub media: PathBuf,
    pub games: PathBuf,
    /// Something smaller that did not work, such as a missing picture.
    pub note: Option<String>,
}

/// Games EmuWiz downloaded that are still in the library folder.
pub fn installed(paths: &HomebrewPaths) -> Result<Vec<Receipt>, String> {
    // Waits for a running import or removal, so a removal that stopped part
    // way is always settled first. The browser reads the list only when it
    // opens and after its own job has finished.
    let receipts = {
        let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
        load_reconciled(paths)?
    };
    Ok(receipts
        .receipts
        .into_iter()
        .filter(|r| {
            r.removed_to.is_none()
                && !r.removing
                && fs::symlink_metadata(&r.path)
                    .is_ok_and(|m| m.file_type().is_file() && m.len() == r.size_bytes)
        })
        .collect())
}

/// Downloads one approved file, checks it, adds it to the library folder and
/// scans that folder only.
pub fn import(
    paths: &HomebrewPaths,
    target: &LibraryTarget,
    project: &HomebrewProjectId,
    approved: &ApprovedDownload,
    details: &ImportDetails,
    backend: &dyn ModDownloadBackend,
    now_unix: u64,
) -> Result<Imported, String> {
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let paths = paths.prepared()?;
    let mut receipts = load_reconciled(&paths)?;
    let downloaded = download(approved, backend, &paths.downloads())?;
    let published = publish(
        &paths,
        &downloaded.path,
        approved,
        &details.title,
        &receipts,
    );
    // EmuWiz's own temporary copy; the library folder holds the game now.
    let _ = fs::remove_file(&downloaded.path);
    let (path, format) = published?;

    let receipt = Receipt {
        project: project.clone(),
        file: approved.filename().into(),
        title: details.title.clone(),
        system: format.system.into(),
        path: path.clone(),
        sha256: downloaded.sha256.clone(),
        size_bytes: downloaded.size_bytes,
        source_url: without_secrets(approved.url()),
        served_by: downloaded
            .provenance
            .payload_hosts
            .last()
            .cloned()
            .unwrap_or_default(),
        page: without_secrets(approved.page()),
        licence: approved.licence().into(),
        licence_basis: approved.basis().into(),
        evidence: approved.evidence().into(),
        downloaded_at_unix: now_unix,
        developer: details.developer.clone(),
        description: details.description.clone(),
        released: details.released.clone(),
        removed_to: None,
        removing: false,
    };
    // The record of an earlier copy that was taken out is kept.
    receipts
        .receipts
        .retain(|r| r.path != path || r.project != *project || r.removed_to.is_some());
    receipts.receipts.push(receipt.clone());
    save_receipts(&paths, &receipts)?;

    let note = artwork(&paths, &receipt, &details.picture_urls, backend)
        .and_then(|()| write_gamelists(&paths, &receipts))
        .err();
    register_and_scan(&paths, target)
        .map_err(|e| format!("The game was saved to {} but could not be added to your library: {e}. Download it again to retry.", path.display()))?;
    Ok(Imported {
        receipt,
        media: paths.media(),
        games: paths.games(),
        note,
    })
}

/// Takes a downloaded game out of the library, keeping the file.
pub fn remove(
    paths: &HomebrewPaths,
    target: &LibraryTarget,
    path: &Path,
) -> Result<Receipt, String> {
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let paths = paths.prepared()?;
    let mut receipts = load_reconciled(&paths)?;
    let mut done = receipts
        .receipts
        .iter()
        .rfind(|r| r.path == path && r.removed_to.is_none())
        .cloned()
        .ok_or("EmuWiz did not download this file, so it will not move it.")?;
    // Asked before anything moves.
    let listed = source(&paths, target).map_err(|e| e.to_string())?;
    if listed == Some(false) {
        return Err("Your Homebrew game folder is turned off in Sources. Turn it on first.".into());
    }
    // As at import: no folder on the way may be a link to somewhere else.
    let folder = path.parent().unwrap_or(path);
    if !path.starts_with(paths.games())
        || fs::canonicalize(folder).ok().as_deref() != Some(folder)
        || !fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
    {
        return Err("The game's file is not where EmuWiz saved it.".into());
    }
    // Only the file that was checked is moved: whatever else appears at
    // the same name later is never moved away or deleted.
    let checked = checked_file(path, &done.sha256)?;
    fs::create_dir_all(paths.removed()).map_err(|e| e.to_string())?;
    if fs::canonicalize(paths.removed()).ok() != Some(paths.removed()) {
        return Err("The removed-games folder is not a plain folder.".into());
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let kept = (0..1000)
        .map(|n| {
            paths
                .removed()
                .join(format!("{}-{n}-{name}", &done.sha256[..12]))
        })
        .find(|candidate| {
            fs::symlink_metadata(candidate).is_err()
                && fs::symlink_metadata(leaving(candidate)).is_err()
        })
        .ok_or("The removed-games folder is full.")?;
    // Recorded first, as pending: a stop part way is finished or undone the
    // next time the receipts are read.
    let before = receipts.clone();
    let set = |receipts: &mut Receipts, removing: bool| {
        for receipt in &mut receipts.receipts {
            if receipt.path == path && receipt.removed_to.as_ref().is_none_or(|to| *to == kept) {
                receipt.removed_to = Some(kept.clone());
                receipt.removing = removing;
            }
        }
    };
    set(&mut receipts, true);
    save_receipts(&paths, &receipts)?;
    match take_out(path, &kept, checked) {
        Ok(()) => {}
        Err(Interrupted::Undone(error)) => {
            save_receipts(&paths, &before)?;
            return Err(error);
        }
        Err(Interrupted::Kept(error)) => {
            set(&mut receipts, false);
            save_receipts(&paths, &receipts)?;
            let _ = write_gamelists(&paths, &receipts);
            return Err(error);
        }
    }
    step(Before::Finish);
    set(&mut receipts, false);
    save_receipts(&paths, &receipts)?;
    done.removed_to = Some(kept);
    let _ = write_gamelists(&paths, &receipts);
    // A folder the person took out of Sources is not put back.
    if listed.is_some() {
        register_and_scan(&paths, target).map_err(|e| {
            format!("The file was moved, but the library could not be updated: {e}")
        })?;
    }
    Ok(done)
}

/// The file a directory entry names, by identity. A link to another place
/// or a non-file is not one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
}

impl Identity {
    fn of(metadata: &fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        metadata.file_type().is_file().then(|| Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
        })
    }
    fn same_file(self, other: Option<Self>) -> bool {
        other.is_some_and(|o| (o.device, o.inode) == (self.device, self.inode))
    }
}

fn entry(path: &Path) -> Option<Identity> {
    fs::symlink_metadata(path)
        .ok()
        .as_ref()
        .and_then(Identity::of)
}

/// The name a file has while it leaves the library folder.
fn leaving(kept: &Path) -> PathBuf {
    let name = kept.file_name().unwrap_or_default().to_string_lossy();
    kept.with_file_name(format!(".{name}.leaving"))
}

/// Hashes the file at `path` through one open handle, and makes sure the name
/// pointed at that same file before and after.
fn checked_file(path: &Path, expected: &str) -> Result<Identity, String> {
    const CHANGED: &str = "The file has changed since EmuWiz saved it, so it was left alone.";
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let opened = file
        .metadata()
        .ok()
        .as_ref()
        .and_then(Identity::of)
        .ok_or(CHANGED)?;
    if entry(path) != Some(opened) {
        return Err(CHANGED.into());
    }
    let hashed = sha256_of(&mut file)?;
    let after = file.metadata().ok().as_ref().and_then(Identity::of);
    if hashed != expected || after != Some(opened) || entry(path) != Some(opened) {
        return Err(CHANGED.into());
    }
    Ok(opened)
}

enum Interrupted {
    /// Nothing moved.
    Undone(String),
    /// The game moved to its kept place, but another file had appeared
    /// at its name; that file was left where it was found.
    Kept(String),
}

/// Moves the checked file to `kept`. No name is deleted unless the same file
/// is known to remain under another name.
fn take_out(path: &Path, kept: &Path, checked: Identity) -> Result<(), Interrupted> {
    let changed = || {
        Interrupted::Undone(
            "The file changed while it was being moved, so it was left alone.".into(),
        )
    };
    // Drops EmuWiz's extra name only while the original name still holds it.
    let unlink_kept = || {
        if let Some(found) = entry(kept)
            && found.same_file(entry(path))
        {
            let _ = fs::remove_file(kept);
        }
    };
    step(Before::Link);
    fs::hard_link(path, kept)
        .map_err(|e| Interrupted::Undone(format!("Could not move the file: {e}")))?;
    if entry(kept) != Some(checked) {
        unlink_kept();
        return Err(changed());
    }
    step(Before::Move);
    let aside = leaving(kept);
    // Never replaces a file that appeared at the passing name.
    if let Err(error) = crate::dat::rename_apply::noclobber::rename_noreplace(path, &aside) {
        unlink_kept();
        return Err(Interrupted::Undone(format!(
            "Could not move the file: {error}"
        )));
    }
    if entry(&aside) == Some(checked) && checked.same_file(entry(kept)) {
        let _ = fs::remove_file(&aside);
        return Ok(());
    }
    // Another file took the game's name just before it moved: it goes back.
    let back = fs::hard_link(&aside, path).and_then(|()| {
        if entry(&aside).is_some_and(|a| a.same_file(entry(path))) {
            fs::remove_file(&aside)
        } else {
            Ok(())
        }
    });
    Err(Interrupted::Kept(match back {
        Ok(()) => format!(
            "Another file appeared where the game was. It was left there, and the game was kept in {}.",
            kept.display()
        ),
        Err(_) => format!(
            "Another file appeared where the game was. The game was kept in {} and the other file in {}.",
            kept.display(),
            aside.display()
        ),
    }))
}

/// Finishes or undoes a removal that stopped part way. Returns whether any
/// receipt changed. A state it cannot explain is left pending and untouched.
fn reconcile(receipts: &mut Receipts) -> bool {
    let mut changed = false;
    for receipt in receipts.receipts.iter_mut().filter(|r| r.removing) {
        let Some(kept) = receipt.removed_to.clone() else {
            receipt.removing = false;
            changed = true;
            continue;
        };
        let aside = leaving(&kept);
        let (game, saved, moving) = (entry(&receipt.path), entry(&kept), entry(&aside));
        let settled = match (game, saved, moving) {
            // Stopped before the file was linked: nothing moved.
            (Some(_), None, None) => Some(false),
            // Linked but not moved: drop the extra name.
            (Some(game), Some(saved), None) if game.same_file(Some(saved)) => {
                fs::remove_file(&kept).is_ok().then_some(false)
            }
            // Moved: drop the passing name.
            (None, Some(saved), Some(moving)) if saved.same_file(Some(moving)) => {
                fs::remove_file(&aside).is_ok().then_some(true)
            }
            (None, Some(_), None) => Some(true),
            _ => None,
        };
        match settled {
            Some(true) => receipt.removing = false,
            Some(false) => {
                receipt.removing = false;
                receipt.removed_to = None;
            }
            None => continue,
        }
        changed = true;
    }
    changed
}

fn load_reconciled(paths: &HomebrewPaths) -> Result<Receipts, String> {
    let mut receipts = load_receipts(paths)?;
    if reconcile(&mut receipts) {
        save_receipts(paths, &receipts)?;
        let _ = write_gamelists(paths, &receipts);
    }
    Ok(receipts)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Before {
    Link,
    Move,
    Finish,
}

#[cfg(test)]
type StepHook = Option<(Before, Box<dyn FnOnce()>)>;
#[cfg(test)]
thread_local! {
    static AT_STEP: std::cell::RefCell<StepHook> = const { std::cell::RefCell::new(None) };
}

/// Lets a test act between the steps of a removal.
fn step(at: Before) {
    #[cfg(test)]
    {
        let hook = AT_STEP.with(|h| {
            let mut h = h.borrow_mut();
            if h.as_ref().is_some_and(|(s, _)| *s == at) {
                h.take()
            } else {
                None
            }
        });
        if let Some((_, run)) = hook {
            run();
        }
    }
    #[cfg(not(test))]
    let _ = at;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RomFormat {
    pub system: &'static str,
    pub extension: &'static str,
    pub platform: &'static str,
}

const NES: RomFormat = RomFormat {
    system: "nes",
    extension: "nes",
    platform: "NES",
};
const GBA: RomFormat = RomFormat {
    system: "gba",
    extension: "gba",
    platform: "Game Boy Advance",
};
const GB: RomFormat = RomFormat {
    system: "gb",
    extension: "gb",
    platform: "Game Boy",
};
const GBC: RomFormat = RomFormat {
    system: "gbc",
    extension: "gbc",
    platform: "Game Boy Color",
};

/// The system a file is for, from its own header. A Game Boy file's colour
/// flag picks `.gb` or `.gbc`, matching how the library scan reads them.
pub fn inspect_rom(bytes: &[u8]) -> Option<RomFormat> {
    use crate::gb_header_evidence::{GB_MIN_ROM_BYTES, GbColorSupport, parse_gb_header};
    if bytes.starts_with(b"NES\x1a") && bytes.len() >= 16 + 8 * 1024 && bytes[4..6] != [0, 0] {
        return Some(NES);
    }
    if bytes.len() as u64 >= GB_MIN_ROM_BYTES
        && let Some(header) = parse_gb_header(bytes)
        && header.logo_valid
        && header.header_checksum_valid
    {
        return Some(match header.color_support {
            GbColorSupport::DmgOnly => GB,
            GbColorSupport::CgbEnhanced | GbColorSupport::CgbOnly => GBC,
        });
    }
    // An ARM branch, the fixed header byte, and the header's own checksum.
    let gba = bytes.len() >= 0xC0
        && bytes[3] == 0xEA
        && bytes[0xB2] == 0x96
        && crate::gba_header_evidence::compute_complement_check(bytes) == Some(bytes[0xBD]);
    gba.then_some(GBA)
}

fn same_family(format: RomFormat, claimed: &str) -> bool {
    format.platform == claimed
        || matches!(format.system, "gb" | "gbc") && matches!(claimed, "Game Boy" | "Game Boy Color")
}

/// A file name made from the title: no separators, hidden names or surprises.
fn file_stem(title: &str) -> String {
    let mut stem = String::new();
    for c in title.chars() {
        let c = if c.is_alphanumeric() || " -_'!&+,()".contains(c) {
            c
        } else {
            ' '
        };
        if !(c == ' ' && (stem.is_empty() || stem.ends_with(' '))) {
            stem.push(c);
        }
        if stem.len() >= 80 {
            break;
        }
    }
    let stem = stem.trim().trim_start_matches('-').trim();
    if stem.is_empty() {
        "Homebrew".into()
    } else {
        stem.into()
    }
}

/// Checks a finished download and puts it in the games folder.
fn publish(
    paths: &HomebrewPaths,
    downloaded: &Path,
    approved: &ApprovedDownload,
    title: &str,
    receipts: &Receipts,
) -> Result<(PathBuf, RomFormat), String> {
    let mut bytes = Vec::new();
    fs::File::open(downloaded)
        .and_then(|f| f.take(MAX_ROM_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("The download could not be read: {e}"))?;
    let format = inspect_rom(&bytes)
        .ok_or("The downloaded file is not a game EmuWiz recognises. It was not kept.")?;
    if !same_family(format, approved.platform()) {
        return Err(format!(
            "The downloaded file is {} game, not the {} game its page lists. It was not kept.",
            crate::platform::with_article(format.platform),
            approved.platform()
        ));
    }
    let folder = paths.games().join(format.system);
    fs::create_dir_all(&folder).map_err(|e| format!("Could not make the games folder: {e}"))?;
    if fs::canonicalize(&folder).ok().as_ref() != Some(&folder) {
        return Err("The games folder is not a plain folder.".into());
    }
    let digest = hex(&Sha256::digest(&bytes));
    let stem = file_stem(title);
    // Equal content is not ownership: only a file EmuWiz already holds a
    // receipt for is reused. Anything else keeps its name.
    let ours = |path: &Path| {
        receipts
            .receipts
            .iter()
            .any(|r| r.path == path && r.removed_to.is_none() && !r.removing)
    };
    let names = [format!("{stem}.{}", format.extension)]
        .into_iter()
        .chain((1..100).map(|n| match n {
            1 => format!("{stem} ({}).{}", &digest[..8], format.extension),
            n => format!("{stem} ({}-{n}).{}", &digest[..8], format.extension),
        }));
    for name in names {
        let path = folder.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                // EmuWiz's own copy of the very same file: nothing to write.
                if ours(&path) && metadata.file_type().is_file() && sha256(&path)? == digest {
                    return Ok((path, format));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                write_new(&path, &bytes).map_err(|e| format!("Could not save the game: {e}"))?;
                return Ok((path, format));
            }
            Err(error) => return Err(format!("Could not save the game: {error}")),
        }
    }
    Err("Another file already uses this game's name. Nothing was replaced.".into())
}

/// Whether the Homebrew game folder is in Sources, and turned on.
fn source(paths: &HomebrewPaths, target: &LibraryTarget) -> crate::Result<Option<bool>> {
    let games = paths.games();
    match fs::symlink_metadata(&target.config) {
        Ok(_) => Ok(crate::load_source_folder_configs_from(&target.config)?
            .into_iter()
            .find(|source| source.path == games)
            .map(|source| source.enabled)),
        Err(_) => Ok(None),
    }
}

fn register_and_scan(paths: &HomebrewPaths, target: &LibraryTarget) -> crate::Result<()> {
    let games = paths.games();
    fs::create_dir_all(&games).map_err(|e| crate::ArchiveFsError::io(games.clone(), e))?;
    match source(paths, target)? {
        None => {
            crate::add_source_folder_at(&target.config, &target.database, &games)?;
        }
        Some(false) => {
            return Err(crate::ArchiveFsError::Config(
                "your Homebrew game folder is turned off in Sources".into(),
            ));
        }
        Some(true) => {}
    }
    let summary =
        crate::scan_source_folder_at(&target.config, &target.database, &games, SCAN_TRIGGER)?;
    match summary.folder_errors.into_iter().next() {
        Some((_, error)) => Err(crate::ArchiveFsError::Scanner(error)),
        None => Ok(()),
    }
}

/// Saves the title's first two pictures where the gamelist expects them.
fn artwork(
    paths: &HomebrewPaths,
    receipt: &Receipt,
    urls: &[String],
    backend: &dyn ModDownloadBackend,
) -> Result<(), String> {
    let Some(stem) = receipt.path.file_stem().and_then(|s| s.to_str()) else {
        return Ok(());
    };
    let mut failed = None;
    let mut saved = Vec::new();
    for url in urls.iter().take(2) {
        match saved_picture(backend, &paths.pictures(), url).and_then(|path| {
            fs::read(path).map_err(|e| format!("The picture could not be read: {e}"))
        }) {
            Ok(bytes) => saved.push(bytes),
            Err(error) => failed = Some(format!("A picture was not available: {error}")),
        }
    }
    let media = paths.media().join("downloaded_media").join(&receipt.system);
    // With one picture it serves as both.
    let second = saved.get(1).or(saved.first());
    for (folder, bytes) in [("covers", saved.first()), ("screenshots", second)] {
        let Some(bytes) = bytes else { continue };
        let Some(extension) = picture_extension(bytes) else {
            continue;
        };
        let path = media.join(folder).join(format!("{stem}.{extension}"));
        write_atomic(&path, bytes).map_err(|e| format!("A picture could not be saved: {e}"))?;
    }
    // Pictures are a bonus; the gamelist is still written.
    if saved.is_empty()
        && let Some(error) = failed
    {
        log::debug!("homebrew artwork: {error}");
    }
    Ok(())
}

/// Rewrites EmuWiz's own gamelists from the receipts.
fn write_gamelists(paths: &HomebrewPaths, receipts: &Receipts) -> Result<(), String> {
    let mut systems: BTreeMap<&str, String> = BTreeMap::new();
    for (index, receipt) in receipts.receipts.iter().enumerate() {
        let body = systems.entry(receipt.system.as_str()).or_default();
        // One entry for each file, although two catalogues may list it.
        let superseded = receipts.receipts[index + 1..]
            .iter()
            .any(|later| later.removed_to.is_none() && later.path == receipt.path);
        if receipt.removed_to.is_some() || superseded {
            continue;
        }
        let Some(name) = receipt.path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        body.push_str("  <game>\n");
        let mut field = |tag: &str, value: &str| {
            let clean: String = value
                .chars()
                .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                .collect();
            body.push_str(&format!(
                "    <{tag}>{}</{tag}>\n",
                quick_xml::escape::escape(clean.as_str())
            ));
        };
        field("path", &format!("./{name}"));
        field("name", &receipt.title);
        if let Some(value) = &receipt.description {
            field("desc", value);
        }
        if let Some(value) = &receipt.developer {
            field("developer", value);
        }
        if let Some(date) = receipt.released.as_deref().filter(|d| d.len() == 10) {
            field("releasedate", &format!("{}T000000", date.replace('-', "")));
        }
        body.push_str("  </game>\n");
    }
    let media = paths.media();
    fs::create_dir_all(media.join("downloaded_media")).map_err(|e| e.to_string())?;
    for (system, body) in systems {
        let path = media.join("gamelists").join(system).join("gamelist.xml");
        let xml = format!("<?xml version=\"1.0\"?>\n<gameList>\n{body}</gameList>\n");
        write_atomic(&path, xml.as_bytes())
            .map_err(|e| format!("The game's details could not be saved: {e}"))?;
    }
    Ok(())
}

fn load_receipts(paths: &HomebrewPaths) -> Result<Receipts, String> {
    match fs::read(paths.receipts()) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("EmuWiz's record of downloaded homebrew could not be read: {e}")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Receipts::default()),
        Err(error) => Err(format!(
            "EmuWiz's record of downloaded homebrew could not be read: {error}"
        )),
    }
}

fn save_receipts(paths: &HomebrewPaths, receipts: &Receipts) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(receipts).map_err(|e| e.to_string())?;
    write_atomic(&paths.receipts(), &bytes)
        .map_err(|e| format!("EmuWiz's record of downloaded homebrew could not be saved: {e}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(path: &Path) -> Result<String, String> {
    sha256_of(&mut fs::File::open(path).map_err(|e| e.to_string())?)
}

fn sha256_of(file: &mut fs::File) -> Result<String, String> {
    let mut hasher = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        match file.read(&mut buffer).map_err(|e| e.to_string())? {
            0 => break,
            n => hasher.update(&buffer[..n]),
        }
    }
    Ok(hex(&hasher.finalize()))
}

fn temporary(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(
        ".emuwiz-homebrew-{}-{}.partial",
        std::process::id(),
        TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(temporary)
}

/// Creates `path` whole or not at all; never replaces anything.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = temporary(path, bytes)?;
    let linked = fs::hard_link(&temporary, path);
    let _ = fs::remove_file(&temporary);
    linked
}

/// Replaces one of EmuWiz's own files whole or not at all.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = temporary(path, bytes)?;
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

#[cfg(test)]
#[path = "homebrew_library/tests.rs"]
mod tests;
