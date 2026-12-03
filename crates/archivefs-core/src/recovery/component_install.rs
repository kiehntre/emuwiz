//! Installing a missing emulator component after the person confirms, with
//! Undo (owner decision 2026-12-02).
//!
//! A component is a small, fixed set of files an emulator needs and EmuWiz
//! can supply from something already on this computer: a verified copy of a
//! file another emulator already uses, or a short text file. The first is
//! FS-UAE's IPF plugin ([`plan_fsuae_caps_plugin`]); others plug in by
//! building a [`ComponentInstallPlan`].
//!
//! Safety rules:
//! - Nothing happens until [`apply`] is called with a plan the person saw.
//! - Existing files are never overwritten or edited: a plan whose target
//!   already exists is refused, so the person's configuration is untouched.
//! - A copied source is re-verified (regular file, same SHA-256 as planned)
//!   on the very handle it is copied from; each file is written to a private
//!   temporary name, synced and moved into place without replacing anything.
//! - Every file and folder created is recorded with its SHA-256 in a receipt
//!   (the journal) before EmuWiz reports success. [`undo`] removes only files
//!   whose bytes still match the receipt and only folders it created that
//!   are empty again; anything changed since is left alone and reported.
//! - A failure part-way removes what that attempt created.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Largest file a component may copy.
const MAX_COMPONENT_BYTES: u64 = 64 * 1024 * 1024;
/// Folder (inside EmuWiz's data) holding install receipts.
pub const RECEIPTS_FOLDER: &str = "component-installs";
const RECEIPT_VERSION: u32 = 1;

/// Where one planned file's bytes come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedSource {
    /// A verified copy of an existing file (its SHA-256 when planned).
    Copy { from: PathBuf, sha256: String },
    /// A short text file EmuWiz writes.
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub target: PathBuf,
    pub source: PlannedSource,
}

/// What would be installed, shown to the person before they confirm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentInstallPlan {
    /// Stable id, e.g. `fsuae-capsimg`.
    pub component: String,
    /// What the person sees, e.g. "FS-UAE's IPF plugin".
    pub title: String,
    /// The folder everything is created under.
    pub root: PathBuf,
    pub files: Vec<PlannedFile>,
}

impl ComponentInstallPlan {
    /// One line per file, for the confirmation.
    pub fn describe(&self) -> Vec<String> {
        self.files
            .iter()
            .map(|file| match &file.source {
                PlannedSource::Copy { from, .. } => {
                    format!("Copy {} to {}", from.display(), file.target.display())
                }
                PlannedSource::Text(_) => format!("Create {}", file.target.display()),
            })
            .collect()
    }
}

/// The journal of one install: everything created, so Undo can remove
/// exactly that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallReceipt {
    pub version: u32,
    pub component: String,
    pub title: String,
    pub root: PathBuf,
    /// Created files and the SHA-256 of what was written.
    pub files: Vec<(PathBuf, String)>,
    /// Folders created, deepest last.
    pub folders: Vec<PathBuf>,
}

/// The result of [`undo`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UndoReport {
    pub removed: Vec<PathBuf>,
    /// Files or folders left because they changed or are no longer empty.
    pub kept: Vec<PathBuf>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Reads a regular, non-link file of bounded size.
fn read_regular(path: &Path) -> Result<Vec<u8>, String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    if !metadata.is_file() || metadata.len() > MAX_COMPONENT_BYTES {
        return Err(format!("{} is not a usable file.", path.display()));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_COMPONENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    Ok(bytes)
}

/// SHA-256 of an existing regular file, for building a plan.
pub fn file_sha256(path: &Path) -> Result<String, String> {
    read_regular(path).map(|bytes| sha256_hex(&bytes))
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Checks a plan before anything is written: every target is under the
/// plan's root, none exists, and every copy source still has its planned
/// bytes.
fn check(plan: &ComponentInstallPlan) -> Result<Vec<(PathBuf, Vec<u8>)>, String> {
    if plan.files.is_empty() || !plan.root.is_absolute() {
        return Err("Nothing to install.".into());
    }
    let mut contents = Vec::new();
    for file in &plan.files {
        if !file.target.starts_with(&plan.root)
            || file
                .target
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(format!(
                "{} is outside {}.",
                file.target.display(),
                plan.root.display()
            ));
        }
        if exists(&file.target) {
            return Err(format!(
                "{} already exists; EmuWiz never replaces an existing file.",
                file.target.display()
            ));
        }
        let bytes = match &file.source {
            PlannedSource::Copy { from, sha256 } => {
                let bytes = read_regular(from)?;
                if &sha256_hex(&bytes) != sha256 {
                    return Err(format!(
                        "{} changed since it was checked; check again.",
                        from.display()
                    ));
                }
                bytes
            }
            PlannedSource::Text(text) => text.as_bytes().to_vec(),
        };
        contents.push((file.target.clone(), bytes));
    }
    Ok(contents)
}

/// Creates the missing folders above `path`, recording each one created.
fn create_folders(path: &Path, created: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut missing = Vec::new();
    let mut current = path;
    while !exists(current) {
        missing.push(current.to_path_buf());
        current = current
            .parent()
            .ok_or_else(|| format!("{} has no existing parent.", path.display()))?;
    }
    if !fs::symlink_metadata(current).is_ok_and(|m| m.is_dir()) {
        return Err(format!("{} is not a folder.", current.display()));
    }
    for folder in missing.into_iter().rev() {
        fs::DirBuilder::new()
            .mode(0o755)
            .create(&folder)
            .map_err(|error| format!("{} could not be created: {error}", folder.display()))?;
        created.push(folder);
    }
    Ok(())
}

/// Writes `bytes` to a private temporary file beside `target`, syncs it and
/// links it into place, which fails rather than replace an existing file.
fn write_new(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let folder = target.parent().ok_or("A file needs a folder.")?;
    let temporary = tempfile::Builder::new()
        .prefix(".emuwiz-install-")
        .tempfile_in(folder)
        .map_err(|error| format!("{} could not be written: {error}", folder.display()))?;
    let mut file = temporary.as_file();
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{} could not be written: {error}", target.display()))?;
    temporary
        .persist_noclobber(target)
        .map_err(|error| format!("{} could not be created: {}", target.display(), error.error))?;
    Ok(())
}

fn receipt_path(receipts: &Path, component: &str, root: &Path) -> PathBuf {
    let key = sha256_hex(root.as_os_str().as_encoded_bytes());
    receipts.join(format!("{component}-{}.json", &key[..16]))
}

/// The receipt of an earlier install of `component` under `root`, if any.
pub fn find_receipt(receipts: &Path, component: &str, root: &Path) -> Option<InstallReceipt> {
    let bytes = read_regular(&receipt_path(receipts, component, root)).ok()?;
    serde_json::from_slice::<InstallReceipt>(&bytes)
        .ok()
        .filter(|receipt| receipt.version == RECEIPT_VERSION && receipt.root == root)
}

fn remove_created(files: &[(PathBuf, String)], folders: &[PathBuf]) -> UndoReport {
    let mut report = UndoReport::default();
    for (path, sha256) in files {
        let unchanged = read_regular(path).is_ok_and(|bytes| &sha256_hex(&bytes) == sha256);
        if unchanged && fs::remove_file(path).is_ok() {
            report.removed.push(path.clone());
        } else if exists(path) {
            report.kept.push(path.clone());
        }
    }
    for folder in folders.iter().rev() {
        // `remove_dir` only removes an empty folder.
        if fs::remove_dir(folder).is_ok() {
            report.removed.push(folder.clone());
        } else if exists(folder) {
            report.kept.push(folder.clone());
        }
    }
    report
}

/// Installs `plan` after the person confirmed it and saves its receipt in
/// `receipts`. On any failure, what this call created is removed again.
pub fn apply(plan: &ComponentInstallPlan, receipts: &Path) -> Result<InstallReceipt, String> {
    let contents = check(plan)?;
    // A stale receipt for files that are gone is replaced; a receipt for
    // files still present means this is not a fresh install.
    if find_receipt(receipts, &plan.component, &plan.root)
        .is_some_and(|old| old.files.iter().any(|(file, _)| exists(file)))
    {
        return Err("An earlier install of this component is still in place.".into());
    }
    let mut receipt = InstallReceipt {
        version: RECEIPT_VERSION,
        component: plan.component.clone(),
        title: plan.title.clone(),
        root: plan.root.clone(),
        files: Vec::new(),
        folders: Vec::new(),
    };
    let result = (|| {
        for (target, bytes) in &contents {
            let folder = target.parent().ok_or("A file needs a folder.")?;
            create_folders(folder, &mut receipt.folders)?;
            write_new(target, bytes)?;
            receipt.files.push((target.clone(), sha256_hex(bytes)));
        }
        let mut no_folders = Vec::new();
        create_folders(receipts, &mut no_folders)?;
        let json = serde_json::to_vec_pretty(&receipt).map_err(|error| error.to_string())?;
        let path = receipt_path(receipts, &plan.component, &plan.root);
        let _ = fs::remove_file(&path);
        write_new(&path, &json)
    })();
    match result {
        Ok(()) => Ok(receipt),
        Err(error) => {
            remove_created(&receipt.files, &receipt.folders);
            Err(error)
        }
    }
}

/// Removes what `receipt` installed (only unchanged files and folders that
/// are empty again), then its receipt.
pub fn undo(receipt: &InstallReceipt, receipts: &Path) -> UndoReport {
    let report = remove_created(&receipt.files, &receipt.folders);
    if report
        .kept
        .iter()
        .all(|path| !receipt.files.iter().any(|(file, _)| file == path))
    {
        let _ = fs::remove_file(receipt_path(receipts, &receipt.component, &receipt.root));
    }
    report
}

/// The default receipts folder inside EmuWiz's data.
pub fn default_receipts_folder() -> Option<PathBuf> {
    crate::app_dirs::data_dir()
        .ok()
        .map(|data| data.join(RECEIPTS_FOLDER))
}

/// Component id of FS-UAE's IPF plugin.
pub const FSUAE_CAPSIMG: &str = "fsuae-capsimg";

/// Plans FS-UAE's IPF plugin under `plugins_dir` from the first `sources`
/// folder holding a `capsimg.so` this computer can load (RetroArch's system
/// folders: the same library PUAE uses). `None` if no usable copy exists.
pub fn plan_fsuae_caps_plugin(
    plugins_dir: &Path,
    sources: &[PathBuf],
) -> Result<ComponentInstallPlan, String> {
    use crate::launch::amiga_caps_plugin::{
        CAPS_PLUGIN_FILE, fsuae_caps_plugin_files, fsuae_plugin_ini_text, require_caps_plugin,
    };
    let (ini, library) = fsuae_caps_plugin_files(plugins_dir)
        .ok_or("FS-UAE's IPF plugin has no build for this kind of computer.")?;
    let source = sources
        .iter()
        .find(|folder| require_caps_plugin(Some(folder)).is_ok())
        .map(|folder| folder.join(CAPS_PLUGIN_FILE))
        .ok_or(
            "No usable capsimg.so was found in RetroArch's system folder, so the plugin cannot be installed from this computer.",
        )?;
    let mut files = Vec::new();
    if !exists(&library) {
        files.push(PlannedFile {
            target: library,
            source: PlannedSource::Copy {
                sha256: file_sha256(&source)?,
                from: source,
            },
        });
    }
    if !exists(&ini) {
        files.push(PlannedFile {
            target: ini,
            source: PlannedSource::Text(fsuae_plugin_ini_text().to_string()),
        });
    }
    if files.is_empty() {
        return Err("The plugin's files are already there.".into());
    }
    Ok(ComponentInstallPlan {
        component: FSUAE_CAPSIMG.into(),
        title: "FS-UAE's IPF plugin".into(),
        root: plugins_dir.to_path_buf(),
        files,
    })
}

#[cfg(test)]
#[path = "component_install_tests.rs"]
mod tests;
