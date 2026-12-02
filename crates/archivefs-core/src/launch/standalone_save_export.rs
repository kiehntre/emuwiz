//! Copies a save EmuWiz keeps to where a standalone emulator can use it.
//!
//! Shared by every standalone emulator whose saves EmuWiz keeps (Snes9x
//! today). The rules:
//!
//! * the copy gets the exact file name the emulator looks for;
//! * an existing file there is never overwritten unless the person chose
//!   Replace, and then it is backed up first (CHRONOS's verified backup);
//! * nothing is written beside a game unless the person allowed it for this
//!   export; nothing is written into EmuWiz's own save folders;
//! * the copy is written whole and read back before it counts.
//!
//! The folder the person last chose is remembered per emulator.

use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The largest save copied (battery saves are KiB; this bounds a mistake).
const MAX_SAVE_BYTES: u64 = 16 * 1024 * 1024;

/// One export.
#[derive(Debug, Clone)]
pub struct SaveExport<'a> {
    /// EmuWiz's save; only read.
    pub source: &'a Path,
    pub folder: &'a Path,
    /// The name the emulator looks for, e.g. `Game (USA).srm`.
    pub file_name: &'a OsStr,
    /// The game's own folder, written only with `allow_game_folder`.
    pub game_folder: Option<&'a Path>,
    pub allow_game_folder: bool,
    /// Folders never written into (EmuWiz's own save folders).
    pub protected: &'a [PathBuf],
    /// The person chose Replace for an existing file.
    pub replace: bool,
    /// Where a replaced file is backed up.
    pub backup_root: &'a Path,
    /// For the backup record, e.g. "Snes9x".
    pub emulator: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportDone {
    Written(PathBuf),
    /// The earlier file was backed up to `backup` first.
    Replaced {
        path: PathBuf,
        backup: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportStopped {
    /// A file of that name is there: ask Replace, elsewhere or cancel.
    Exists(PathBuf),
    /// The folder is the game's own: ask before writing beside the game.
    GameFolder(PathBuf),
    Refused(String),
}

impl std::fmt::Display for ExportStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exists(path) => {
                write!(f, "{} already exists. Nothing was changed.", path.display())
            }
            Self::GameFolder(path) => write!(
                f,
                "{} is the game's own folder, which EmuWiz leaves alone unless you allow it. Nothing was changed.",
                path.display()
            ),
            Self::Refused(why) => f.write_str(why),
        }
    }
}

fn refused(why: impl Into<String>) -> ExportStopped {
    ExportStopped::Refused(why.into())
}

/// The same folder, compared after resolving links where it exists.
fn same_folder(a: &Path, b: &Path) -> bool {
    let resolve = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    resolve(a) == resolve(b)
}

fn inside(folder: &Path, root: &Path) -> bool {
    let resolve = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    resolve(folder).starts_with(resolve(root))
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, ExportStopped> {
    let meta = fs::symlink_metadata(path)
        .map_err(|_| refused("EmuWiz has no save for this game yet. Nothing was changed."))?;
    if !meta.is_file() || meta.len() > MAX_SAVE_BYTES {
        return Err(refused(format!(
            "{} is not a save EmuWiz can export. Nothing was changed.",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_SAVE_BYTES).read_to_end(&mut bytes))
        .map_err(|error| refused(format!("Could not read {}: {error}", path.display())))?;
    Ok(bytes)
}

/// Writes `bytes` to a new file beside `target`, reads it back, then renames
/// it into place (`replace`) or links it in only if `target` is still free.
fn place(target: &Path, bytes: &[u8], replace: bool) -> Result<(), ExportStopped> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut temporary = target.as_os_str().to_os_string();
    temporary.push(format!(".emuwiz-export-{}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    let _ = fs::remove_file(&temporary);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
    let result = written
        .map_err(|error| refused(format!("Could not write {}: {error}", temporary.display())))
        .and_then(|()| match fs::read(&temporary) {
            Ok(back) if back == bytes => Ok(()),
            _ => Err(refused(
                "The copy did not read back the same. Nothing was changed.",
            )),
        })
        .and_then(|()| {
            if replace {
                fs::rename(&temporary, target)
            } else {
                // A hard link fails if the name was taken meanwhile.
                fs::hard_link(&temporary, target)
            }
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::AlreadyExists => ExportStopped::Exists(target.to_path_buf()),
                _ => refused(format!("Could not write {}: {error}", target.display())),
            })
        });
    let _ = fs::remove_file(&temporary);
    result
}

pub fn export_save_to(export: &SaveExport<'_>) -> Result<ExportDone, ExportStopped> {
    let name = Path::new(export.file_name);
    if name.components().count() != 1 || name.file_name() != Some(export.file_name) {
        return Err(refused("The save's file name is not a plain name."));
    }
    if export
        .protected
        .iter()
        .any(|root| inside(export.folder, root))
    {
        return Err(refused(
            "That folder is where EmuWiz keeps its own saves. Choose another folder.",
        ));
    }
    if let Some(game_folder) = export.game_folder
        && same_folder(export.folder, game_folder)
        && !export.allow_game_folder
    {
        return Err(ExportStopped::GameFolder(export.folder.to_path_buf()));
    }
    let bytes = read_bounded(export.source)?;
    fs::create_dir_all(export.folder).map_err(|error| {
        refused(format!(
            "Could not create {}: {error}",
            export.folder.display()
        ))
    })?;
    let target = export.folder.join(export.file_name);
    match fs::symlink_metadata(&target) {
        Err(_) => {
            place(&target, &bytes, false)?;
            Ok(ExportDone::Written(target))
        }
        Ok(meta) if !meta.is_file() => Err(refused(format!(
            "{} is not a plain file, so it is left alone. Nothing was changed.",
            target.display()
        ))),
        Ok(_) if !export.replace => Err(ExportStopped::Exists(target)),
        Ok(_) => {
            let backup = keep_a_copy(&target, export)?;
            place(&target, &bytes, true)?;
            Ok(ExportDone::Replaced {
                path: target,
                backup,
            })
        }
    }
}

/// The file about to be replaced, kept with CHRONOS's verified backup.
fn keep_a_copy(target: &Path, export: &SaveExport<'_>) -> Result<PathBuf, ExportStopped> {
    let mut folders = export.protected.to_vec();
    folders.push(export.folder.to_path_buf());
    let describe = crate::save_library::preserve::Describe {
        what: "Save replaced by an export".into(),
        emulator: export.emulator.into(),
        product_code: None,
        title: target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
    };
    crate::save_library::preserve::back_up(
        target,
        &describe,
        export.backup_root,
        &folders,
        &crate::save_library::storage::Guard::default(),
    )
    .map(|backup| backup.location)
    .map_err(|error| {
        refused(format!(
            "The existing save could not be backed up, so it was not replaced: {error:?}"
        ))
    })
}

const REMEMBERED: &str = "standalone-save-export-folders.json";

fn remembered_file(config_dir: &Path) -> PathBuf {
    config_dir.join(REMEMBERED)
}

/// The folder last chosen for `emulator`, if any.
pub fn remembered_folder(config_dir: &Path, emulator: &str) -> Option<PathBuf> {
    let bytes = fs::read(remembered_file(config_dir)).ok()?;
    let folders: std::collections::BTreeMap<String, PathBuf> =
        serde_json::from_slice(&bytes).ok()?;
    folders.get(emulator).cloned()
}

/// Remembers `folder` for `emulator`.
pub fn remember_folder(config_dir: &Path, emulator: &str, folder: &Path) -> Result<(), String> {
    let file = remembered_file(config_dir);
    let mut folders: std::collections::BTreeMap<String, PathBuf> = fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    folders.insert(emulator.to_string(), folder.to_path_buf());
    let text = serde_json::to_vec_pretty(&folders).map_err(|error| error.to_string())?;
    fs::create_dir_all(config_dir).map_err(|error| error.to_string())?;
    let temporary = file.with_extension("json.new");
    fs::write(&temporary, text)
        .and_then(|()| fs::rename(&temporary, &file))
        .map_err(|error| format!("Could not remember the folder: {error}"))
}

#[cfg(test)]
#[path = "standalone_save_export/tests.rs"]
mod tests;
