//! Stage B (owner, 2026-12-02): Play with cheats behaves like normal Play,
//! including settings the person changes while playing. RetroArch runs on a
//! copy of their settings file (it must, so the launch's cheat folder never
//! reaches their own file). When RetroArch saves that copy, as it does on
//! exit for anyone who keeps "save configuration on exit" on, the settings
//! they changed are written to their own `retroarch.cfg` afterwards:
//!
//! - only keys their own file already has, whose value in the copy changed
//!   during play, never a key this launch owns (cheat folder, applied on
//!   load, save folders, save on exit) and never a value naming the launch's
//!   own folder;
//! - only when their file is exactly as it was when the copy was made (a
//!   change made meanwhile, by RetroArch elsewhere or by hand, wins: nothing
//!   is written and the receipt says so);
//! - with a backup of their file first (EmuWiz's data folder, private), then
//!   one atomic replacement, read back.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::super::cheat_launch_plan::RETROARCH_MANDATORY_KEYS;

/// Never written back, whatever happened during play (owner, 2026-12-02:
/// "Never persist temporary cheat settings, memory-access settings or EmuWiz
/// launch overrides"). The launch's own keys are excluded as well.
pub const NEVER_WRITTEN: &[&str] = &[
    // Cheats.
    "cheat_database_path",
    "apply_cheats_after_load",
    "apply_cheats_after_toggle",
    // Memory access and remote commands.
    "stdin_cmd_enable",
    "network_cmd_enable",
    "network_cmd_port",
    "network_remote_enable",
    "network_remote_base_port",
    // What EmuWiz sets for a launch ("--verbose" diagnostics rewrite
    // log_verbosity into the copy on exit).
    "config_save_on_exit",
    "log_verbosity",
    "savefile_directory",
    "savestate_directory",
    "system_directory",
    "savestate_auto_load",
    "auto_overrides_enable",
    "libretro_directory",
    "libretro_info_path",
];

/// Largest settings file handled (as for seeding).
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// What a write-back needs, fixed when the launch's copy is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsWriteback {
    /// The launch's copy RetroArch was given (`--config`).
    pub copy: PathBuf,
    /// The person's own settings file.
    pub real: PathBuf,
    /// The copy exactly as written for the launch.
    pub launched: String,
    /// SHA-256 of the person's file when the copy was made.
    pub real_sha256: [u8; 32],
    /// Keys the launch set itself (never written back).
    pub owned: Vec<String>,
    /// The launch's own folder (a value naming it is never written back).
    pub launch_root: PathBuf,
    /// Where the backup of the person's file goes.
    pub backup_dir: PathBuf,
    /// The launch's home folder (absolute, or `None` when unknown): RetroArch
    /// saves paths under it as `~/…`, which names the same folder and is not
    /// a change.
    pub home: Option<PathBuf>,
}

/// A value with a leading `~/` (or a bare `~`) spelled out against `home`.
fn expanded(value: &str, home: Option<&Path>) -> String {
    match (home, value.strip_prefix('~')) {
        (Some(h), Some("")) => h.to_string_lossy().into_owned(),
        (Some(h), Some(rest)) if rest.starts_with('/') => {
            format!("{}{rest}", h.to_string_lossy().trim_end_matches('/'))
        }
        _ => value.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Writeback {
    /// RetroArch did not change any of the person's settings.
    NothingChanged,
    /// These settings were saved to the person's file; the backup is here.
    Saved { keys: Vec<String>, backup: PathBuf },
    /// Not written, and why (in words).
    NotSaved(String),
}

impl Writeback {
    /// For the receipt.
    pub fn words(&self) -> String {
        match self {
            Self::NothingChanged => "No RetroArch settings were changed during play.".into(),
            Self::Saved { keys, backup } => format!(
                "Settings changed during play were saved to your RetroArch settings ({}); the \
                 file as it was is kept at {}.",
                keys.join(", "),
                backup.display()
            ),
            Self::NotSaved(why) => format!("Settings changed during play were not saved: {why}."),
        }
    }
}

/// `sha256` of bytes.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn read_regular(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{e}"))?;
    if !meta.file_type().is_file() {
        return Err("it is not a plain file".into());
    }
    if meta.len() > MAX_BYTES {
        return Err("it is larger than EmuWiz handles".into());
    }
    fs::read(path).map_err(|e| format!("{e}"))
}

fn key_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') {
        return None;
    }
    t.split_once('=')
        .map(|(k, _)| k.trim())
        .filter(|k| !k.is_empty())
}

fn value_of(line: &str) -> Option<String> {
    let (_, v) = line.split_once('=')?;
    let v = v.trim();
    Some(match v.strip_prefix('"').and_then(|r| r.split_once('"')) {
        Some((inner, _)) => inner.to_string(),
        None => v.split('#').next().unwrap_or("").trim().to_string(),
    })
}

/// Last value of each key.
fn values(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let (Some(k), Some(v)) = (key_of(line), value_of(line)) else {
            continue;
        };
        match out.iter_mut().find(|(ok, _)| ok == k) {
            Some(slot) => slot.1 = v,
            None => out.push((k.to_string(), v)),
        }
    }
    out
}

/// The settings to write: changed in the copy, present in the person's file,
/// not owned by the launch, not naming the launch's folder, writable as a
/// quoted value.
pub fn changed(w: &SettingsWriteback, copy_now: &str, real: &str) -> Vec<(String, String)> {
    let before = values(&w.launched);
    let real_keys = values(real);
    let root = w.launch_root.to_string_lossy();
    let same = |a: &str, b: &str| expanded(a, w.home.as_deref()) == expanded(b, w.home.as_deref());
    values(copy_now)
        .into_iter()
        .filter(|(k, v)| {
            before.iter().any(|(bk, bv)| bk == k && !same(bv, v))
                && real_keys.iter().any(|(rk, rv)| rk == k && !same(rv, v))
                && !w.owned.iter().any(|o| o == k)
                && !RETROARCH_MANDATORY_KEYS.contains(&k.as_str())
                && !NEVER_WRITTEN.contains(&k.as_str())
                && !v.contains(root.as_ref())
                && !expanded(v, w.home.as_deref()).contains(root.as_ref())
                // `~` with no known home could name any folder, the launch's
                // own included: never written.
                && (w.home.is_some() || !v.starts_with('~'))
                && !v.contains('"')
                && !v.contains('\n')
        })
        .collect()
}

/// Runs the write-back once (after RetroArch exited).
pub fn write_back(w: &SettingsWriteback) -> Writeback {
    let copy_now = match read_regular(&w.copy) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(why) => {
            return Writeback::NotSaved(format!("the launch's copy could not be read ({why})"));
        }
    };
    if copy_now == w.launched {
        return Writeback::NothingChanged;
    }
    let real_bytes = match read_regular(&w.real) {
        Ok(b) => b,
        Err(why) => {
            return Writeback::NotSaved(format!("your settings file could not be read ({why})"));
        }
    };
    let Ok(real) = String::from_utf8(real_bytes.clone()) else {
        return Writeback::NotSaved("your settings file is not text".into());
    };
    let keys = changed(w, &copy_now, &real);
    if keys.is_empty() {
        return Writeback::NothingChanged;
    }
    if sha256(&real_bytes) != w.real_sha256 {
        return Writeback::NotSaved(
            "your settings file was changed while you played, and that change is kept".into(),
        );
    }
    let backup = match keep_backup(&w.backup_dir, &real_bytes) {
        Ok(p) => p,
        Err(why) => return Writeback::NotSaved(format!("no backup could be made ({why})")),
    };
    let mut text = String::with_capacity(real.len());
    for line in real.split_inclusive('\n') {
        let replaced = key_of(line)
            .and_then(|k| keys.iter().find(|(ck, _)| ck == k))
            .map(|(k, v)| format!("{k} = \"{v}\"\n"));
        text.push_str(replaced.as_deref().unwrap_or(line));
    }
    if let Err(why) = replace(&w.real, text.as_bytes()) {
        return Writeback::NotSaved(format!("your settings file could not be written ({why})"));
    }
    match read_regular(&w.real) {
        Ok(b) if b == text.as_bytes() => Writeback::Saved {
            keys: keys.into_iter().map(|(k, _)| k).collect(),
            backup,
        },
        _ => Writeback::NotSaved(format!(
            "your settings file did not read back as written; the file as it was is kept at {}",
            backup.display()
        )),
    }
}

fn keep_backup(dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    if fs::symlink_metadata(dir)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("the backup folder is a link".into());
    }
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for n in 0..100u32 {
        let path = dir.join(format!("retroarch-{secs}-{n}.cfg"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path);
        match file {
            Ok(mut f) => {
                f.write_all(bytes).map_err(|e| e.to_string())?;
                f.sync_all().map_err(|e| e.to_string())?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("no free backup name".into())
}

/// Temp file beside `path` (same permissions), then rename over it.
fn replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    let name = path.file_name().ok_or("no name")?.to_string_lossy();
    let mode = fs::symlink_metadata(path)
        .map(|m| m.permissions().mode() & 0o7777)
        .unwrap_or(0o600);
    let temp = dir.join(format!(".{name}.emuwiz-{}", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let done = f
        .write_all(bytes)
        .and_then(|()| f.sync_all())
        .and_then(|()| fs::rename(&temp, path));
    if let Err(e) = done {
        let _ = fs::remove_file(&temp);
        return Err(e.to_string());
    }
    Ok(())
}

#[cfg(test)]
#[path = "settings_writeback/tests.rs"]
mod tests;
