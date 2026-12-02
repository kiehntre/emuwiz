//! Keeps Snes9x's saves out of the game's own folder (#367).
//!
//! Upstream snes9x-gtk and snes9x-qt put battery saves (`.srm`), save states,
//! cheats, patches and exports in the ROM's folder unless their config names
//! other folders (gtk `S9xGetDirectory` falls back to the ROM folder;
//! qt defaults every `*Location` to `ROMDirectory`). EmuWiz treats that folder
//! as read-only source data, so each launch gets:
//!
//! * a private `XDG_CONFIG_HOME` holding a copy of the user's own Snes9x
//!   config (controllers, display and sound stay as the user set them) whose
//!   `[Files]` section is replaced so every folder points at
//! * one persistent save folder per game under EmuWiz's data directory,
//!   named by a digest of the verified game key.
//!
//! A battery save already beside the ROM (from earlier launches) is copied in
//! once, so progress carries over; the original is never changed. Its
//! fingerprint is kept: when the file beside the ROM later changes (Snes9x
//! started on its own), [`outside_save_change`] reports it and the person
//! chooses - [`use_outside_save`] (EmuWiz's copy is backed up first) or
//! [`keep_emuwiz_save`]. Nothing is ever copied either way without that
//! choice. [`export_save`] gives a copy for standalone use.
//!
//! Settings changed during the game (controls, display, sound, shaders,
//! fullscreen) are kept: when Snes9x exits, every setting outside `[Files]`
//! that changed during the session is written into the person's own Snes9x
//! settings (backed up first). EmuWiz's folder settings are never written
//! there.
//!
//! The unix `snes9x` port already keeps everything under `$HOME/.snes9x`, so
//! it is launched exactly as before. A Qt copy in portable mode (its config
//! beside the program) ignores `XDG_CONFIG_HOME`; it is refused rather than
//! allowed to write beside the game.

use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The largest user config copied (a real one is a few KiB).
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// The largest battery save copied in (SNES SRAM is at most 128 KiB).
const MAX_SRAM_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snes9xPort {
    Gtk,
    Qt,
    /// The command-line unix port: saves under `$HOME/.snes9x` already.
    Unix,
}

impl Snes9xPort {
    /// The port, from the executable's file name as discovery accepts it.
    pub fn of(executable: &Path) -> Self {
        match executable.file_name().and_then(|name| name.to_str()) {
            Some("snes9x-gtk") => Self::Gtk,
            Some("snes9x-qt") => Self::Qt,
            _ => Self::Unix,
        }
    }

    fn config_file_name(self) -> Option<&'static str> {
        match self {
            Self::Gtk => Some("snes9x.conf"),
            Self::Qt => Some("snes9x-qt.conf"),
            Self::Unix => None,
        }
    }
}

/// What a launch adds: the child's environment and the game's save folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snes9xSaves {
    pub environment: Vec<(OsString, OsString)>,
    pub save_dir: PathBuf,
    /// Applied when Snes9x exits.
    pub settings: SettingsWriteBack,
}

/// Carries settings changed during a session back to the person's own file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsWriteBack {
    /// The private copy Snes9x read and writes back on exit.
    pub private: PathBuf,
    /// The person's own settings file (empty when there is no home).
    pub user: PathBuf,
    /// The private copy as EmuWiz wrote it.
    pub launched: String,
    /// Where the person's file is copied before it is changed.
    pub backups: PathBuf,
}

/// Where things are read from and written to; `from_environment` in real
/// launches, explicit folders in tests.
#[derive(Debug, Clone)]
pub struct Snes9xSaveRoots {
    /// EmuWiz's data directory.
    pub data_dir: PathBuf,
    /// The user's own config home (`$XDG_CONFIG_HOME` or `~/.config`).
    pub user_config_home: Option<PathBuf>,
}

impl Snes9xSaveRoots {
    pub fn from_environment() -> Result<Self, String> {
        let data_dir = crate::app_dirs::data_dir()
            .map_err(|error| format!("EmuWiz's data folder is unavailable: {error}"))?;
        let user_config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        Ok(Self {
            data_dir,
            user_config_home,
        })
    }
}

/// Prepares the private config and save folder for one launch. `None` for
/// the unix port, which needs nothing.
pub fn prepare_snes9x_saves(
    executable: &Path,
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
) -> Result<Option<Snes9xSaves>, String> {
    let port = Snes9xPort::of(executable);
    let Some(config_name) = port.config_file_name() else {
        return Ok(None);
    };
    if port == Snes9xPort::Qt
        && executable
            .parent()
            .is_some_and(|dir| dir.join(config_name).exists())
    {
        return Err(
            "This Snes9x keeps its settings beside the program, so EmuWiz cannot keep its saves \
             out of your game folder. Nothing was started."
                .into(),
        );
    }
    let digest = hex(&Sha256::digest(game_key.as_bytes()));
    let save_dir = save_folder(game_key, roots);
    let config_home = roots.data_dir.join("snes9x-config").join(&digest);
    let config_dir = config_home.join("snes9x");
    for dir in [&save_dir, &config_dir] {
        private_dir(dir)?;
    }
    let folder = config_value(&save_dir)?;

    let user_file = user_config_file(roots, config_name);
    let user_config = match &user_file {
        Some(path) => read_user_config(path)?,
        None => String::new(),
    };
    let config = with_files_section(&user_config, port, &folder);
    let private = config_dir.join(config_name);
    write_private(&private, config.as_bytes())?;
    seed_battery_save(rom, &save_dir)?;

    Ok(Some(Snes9xSaves {
        environment: vec![("XDG_CONFIG_HOME".into(), config_home.into_os_string())],
        save_dir,
        settings: SettingsWriteBack {
            private,
            user: user_file.unwrap_or_default(),
            launched: config,
            backups: roots.data_dir.join("snes9x-settings-backups"),
        },
    }))
}

/// A folder only the user can open. Symlinks are refused.
fn private_dir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| format!("Could not create {}: {error}", path.display()))?;
    let meta = fs::symlink_metadata(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a plain folder.", path.display()));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("Could not protect {}: {error}", path.display()))
}

/// The save folder as a config value: refused if it holds a character either
/// config reader would split, unquote or treat as a comment.
fn config_value(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("{} is not valid text.", path.display()))?;
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '\\' | '#' | ';' | ','))
    {
        return Err(format!(
            "EmuWiz's save folder {text} has a character Snes9x's settings cannot hold. Nothing \
             was started."
        ));
    }
    Ok(text.to_string())
}

/// The user's own config, or nothing when there is none. Never follows a
/// symlink to something that is not a small regular file.
fn read_user_config(path: &Path) -> Result<String, String> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(format!("Could not read {}: {error}", path.display())),
    };
    if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "{} is not a Snes9x settings file EmuWiz can copy. Nothing was started.",
            path.display()
        ));
    }
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_CONFIG_BYTES).read_to_string(&mut text))
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    Ok(text)
}

/// The user's config with its `[Files]` section replaced by one that sends
/// every folder to `folder`.
pub(crate) fn with_files_section(user: &str, port: Snes9xPort, folder: &str) -> String {
    let mut out = String::new();
    let mut in_files = false;
    for line in user.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_files = trimmed[1..trimmed.len() - 1]
                .trim()
                .eq_ignore_ascii_case("Files");
        }
        if !in_files {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("\n[Files]\n");
    let keys: &[&str] = match port {
        Snes9xPort::Gtk => &[
            "SRAMDirectory",
            "SaveStateDirectory",
            "CheatDirectory",
            "PatchDirectory",
            "ExportDirectory",
        ],
        Snes9xPort::Qt => {
            for kind in ["SRAM", "State", "Cheat", "Patch", "Export"] {
                out.push_str(&format!("{kind}Location=Custom\n"));
            }
            &[
                "SRAMFolder",
                "StateFolder",
                "CheatFolder",
                "PatchFolder",
                "ExportFolder",
            ]
        }
        Snes9xPort::Unix => &[],
    };
    for key in keys {
        out.push_str(&format!("{key}=\"{folder}\"\n"));
    }
    out
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_file()) {
        return Err(format!("{} is not a plain file.", path.display()));
    }
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|error| format!("Could not write {}: {error}", path.display()))
}

/// Copies `<rom stem>.srm` from beside the ROM into the save folder once,
/// when the save folder has none yet. The original is only read.
fn seed_battery_save(rom: &Path, save_dir: &Path) -> Result<(), String> {
    let (Some(folder), Some(stem)) = (rom.parent(), rom.file_stem()) else {
        return Ok(());
    };
    let mut name = stem.to_os_string();
    name.push(".srm");
    let target = save_dir.join(&name);
    if fs::symlink_metadata(&target).is_ok() {
        return Ok(());
    }
    let source = folder.join(&name);
    let Ok(meta) = fs::symlink_metadata(&source) else {
        return Ok(());
    };
    if !meta.is_file() || meta.len() > MAX_SRAM_BYTES {
        return Ok(());
    }
    let bytes = read_small(&source)?;
    write_private(&target, &bytes)?;
    remember(save_dir, &name, &bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// This game's EmuWiz save folder (it may not exist yet).
pub fn save_folder(game_key: &str, roots: &Snes9xSaveRoots) -> PathBuf {
    roots
        .data_dir
        .join("snes9x-saves")
        .join(hex(&Sha256::digest(game_key.as_bytes())))
}

fn user_config_file(roots: &Snes9xSaveRoots, name: &str) -> Option<PathBuf> {
    roots
        .user_config_home
        .as_ref()
        .map(|home| home.join("snes9x").join(name))
}

/// A small regular file's bytes; symlinks and large files are refused.
fn read_small(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if !meta.is_file() || meta.len() > MAX_SRAM_BYTES {
        return Err(format!("{} is not a save EmuWiz can copy.", path.display()));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_SRAM_BYTES).read_to_end(&mut bytes))
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    Ok(bytes)
}

/// Fingerprints of the saves beside the ROM that were copied in or
/// deliberately kept out, by file name.
const SEEN_RECORD: &str = "seen-beside-game.json";

fn seen(save_dir: &Path) -> std::collections::BTreeMap<String, String> {
    fs::read(save_dir.join(SEEN_RECORD))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn remember(save_dir: &Path, name: &std::ffi::OsStr, bytes: &[u8]) -> Result<(), String> {
    let mut record = seen(save_dir);
    record.insert(
        name.to_string_lossy().into_owned(),
        hex(&Sha256::digest(bytes)),
    );
    let text = serde_json::to_vec_pretty(&record)
        .map_err(|error| format!("Could not record the save: {error}"))?;
    replace_private(&save_dir.join(SEEN_RECORD), &text)
}

/// Writes through a temporary file and a rename, so a reader never sees half.
fn replace_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(".emuwiz-new");
    let temporary = PathBuf::from(temporary);
    let _ = fs::remove_file(&temporary);
    write_private(&temporary, bytes)?;
    fs::rename(&temporary, path)
        .map_err(|error| format!("Could not replace {}: {error}", path.display()))
}

/// The save beside the ROM and EmuWiz's copy of it.
struct Pair {
    name: OsString,
    outside: PathBuf,
    inside: PathBuf,
    save_dir: PathBuf,
}

fn pair(rom: &Path, game_key: &str, roots: &Snes9xSaveRoots) -> Option<Pair> {
    let mut name = rom.file_stem()?.to_os_string();
    name.push(".srm");
    let save_dir = save_folder(game_key, roots);
    Some(Pair {
        outside: rom.parent()?.join(&name),
        inside: save_dir.join(&name),
        name,
        save_dir,
    })
}

/// A save beside the game that changed after EmuWiz copied it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutsideChange {
    /// The save beside the game.
    pub outside: PathBuf,
    /// EmuWiz's copy.
    pub inside: PathBuf,
    pub outside_modified_unix: Option<i64>,
    pub inside_modified_unix: Option<i64>,
}

fn modified(path: &Path) -> Option<i64> {
    let time = fs::symlink_metadata(path).ok()?.modified().ok()?;
    Some(time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
}

/// Whether the save beside the game differs both from what was last copied
/// in (or kept out) and from EmuWiz's copy. Only reads.
pub fn outside_save_change(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
) -> Option<OutsideChange> {
    let pair = pair(rom, game_key, roots)?;
    let outside = read_small(&pair.outside).ok()?;
    let inside = read_small(&pair.inside).ok()?;
    let digest = hex(&Sha256::digest(&outside));
    let known = seen(&pair.save_dir);
    if outside == inside || known.get(&*pair.name.to_string_lossy()) == Some(&digest) {
        return None;
    }
    Some(OutsideChange {
        outside_modified_unix: modified(&pair.outside),
        inside_modified_unix: modified(&pair.inside),
        outside: pair.outside,
        inside: pair.inside,
    })
}

/// The person chose the save beside the game: EmuWiz's copy is backed up,
/// then replaced by it. The file beside the game is only read.
pub fn use_outside_save(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
) -> Result<PathBuf, String> {
    let pair = pair(rom, game_key, roots).ok_or("This game has no save name.")?;
    let bytes = read_small(&pair.outside)?;
    let backup = keep_a_copy(&pair, roots)?;
    replace_private(&pair.inside, &bytes)?;
    remember(&pair.save_dir, &pair.name, &bytes)?;
    Ok(backup)
}

/// The person chose EmuWiz's save: the one beside the game is not asked
/// about again until it changes again. Nothing is copied.
pub fn keep_emuwiz_save(rom: &Path, game_key: &str, roots: &Snes9xSaveRoots) -> Result<(), String> {
    let pair = pair(rom, game_key, roots).ok_or("This game has no save name.")?;
    let bytes = read_small(&pair.outside)?;
    remember(&pair.save_dir, &pair.name, &bytes)
}

/// Folders a copy must never be written into: EmuWiz's Snes9x saves and the
/// game's own folder.
fn protected(pair: &Pair, roots: &Snes9xSaveRoots) -> Vec<PathBuf> {
    let mut folders = vec![roots.data_dir.join("snes9x-saves")];
    folders.extend(pair.outside.parent().map(Path::to_path_buf));
    folders
}

/// The one place EmuWiz's copy is kept before it is replaced (CHRONOS's
/// verified backup today; a restorable snapshot once Snes9x has one).
fn keep_a_copy(pair: &Pair, roots: &Snes9xSaveRoots) -> Result<PathBuf, String> {
    let describe = crate::save_library::preserve::Describe {
        what: "SNES battery save".into(),
        emulator: "Snes9x".into(),
        product_code: None,
        title: Some(pair.name.to_string_lossy().into_owned()),
    };
    crate::save_library::preserve::back_up(
        &pair.inside,
        &describe,
        &roots.data_dir.join("save-backups"),
        &protected(pair, roots),
        &crate::save_library::storage::Guard::default(),
    )
    .map(|backup| backup.location)
    .map_err(|error| format!("EmuWiz's save was not backed up, so nothing was changed: {error:?}"))
}

/// A copy of EmuWiz's save for standalone Snes9x in `folder`, never
/// overwriting anything there.
pub fn export_save(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    folder: &Path,
) -> Result<PathBuf, String> {
    let pair = pair(rom, game_key, roots).ok_or("This game has no save name.")?;
    if fs::symlink_metadata(&pair.inside).is_err() {
        return Err("EmuWiz has no save for this game yet.".into());
    }
    crate::save_library::preserve::export_copy(
        &pair.inside,
        folder,
        &protected(&pair, roots),
        &crate::save_library::storage::Guard::default(),
    )
    .map_err(|error| format!("The save was not exported: {error:?}"))
}

/// `(section, key)` of a settings line, sections compared without case.
fn settings_lines(text: &str) -> Vec<(Option<(String, String)>, &str)> {
    let mut section = String::new();
    text.lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
                return (None, line);
            }
            if trimmed.starts_with('#') || trimmed.starts_with(';') {
                return (None, line);
            }
            match trimmed.split_once('=') {
                Some((key, _)) if !key.trim().is_empty() => {
                    (Some((section.clone(), key.trim().to_string())), line)
                }
                _ => (None, line),
            }
        })
        .collect()
}

fn section_name(text: &str, wanted: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let trimmed = line.trim();
        (trimmed.starts_with('[')
            && trimmed.ends_with(']')
            && trimmed[1..trimmed.len() - 1]
                .trim()
                .eq_ignore_ascii_case(wanted))
        .then(|| trimmed[1..trimmed.len() - 1].trim().to_string())
    })
}

/// `user` with every setting outside `[Files]` that differs between
/// `launched` and `exited` taken from `exited`. Settings nobody changed stay
/// exactly as in `user`. `None` when nothing changed.
pub(crate) fn merged_settings(user: &str, launched: &str, exited: &str) -> Option<String> {
    let before: std::collections::BTreeMap<_, _> = settings_lines(launched)
        .into_iter()
        .filter_map(|(key, line)| Some((key?, line.trim().to_string())))
        .collect();
    let mut changed: Vec<((String, String), String)> = Vec::new();
    for (key, line) in settings_lines(exited) {
        let Some(key) = key else { continue };
        if key.0 == "files" || before.get(&key) == Some(&line.trim().to_string()) {
            continue;
        }
        changed.retain(|(k, _)| k != &key);
        changed.push((key, line.trim().to_string()));
    }
    if changed.is_empty() {
        return None;
    }
    let mut pending = changed.clone();
    let mut out: Vec<String> = Vec::new();
    let mut section = String::new();
    let flush =
        |out: &mut Vec<String>, pending: &mut Vec<((String, String), String)>, section: &str| {
            let mut rest = Vec::new();
            for (key, line) in pending.drain(..) {
                if key.0 == section {
                    out.push(line);
                } else {
                    rest.push((key, line));
                }
            }
            *pending = rest;
        };
    for (key, line) in settings_lines(user) {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            // New keys of the section just ended go at its end.
            while out.last().is_some_and(|l: &String| l.trim().is_empty()) {
                out.pop();
            }
            flush(&mut out, &mut pending, &section);
            if !out.is_empty() {
                out.push(String::new());
            }
            section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            out.push(line.to_string());
            continue;
        }
        match key.and_then(|key| changed.iter().find(|(k, _)| *k == key).cloned()) {
            Some((key, new)) => {
                out.push(new);
                pending.retain(|(k, _)| *k != key);
            }
            None => out.push(line.to_string()),
        }
    }
    flush(&mut out, &mut pending, &section);
    // Sections the person's file does not have yet.
    let mut sections: Vec<String> = Vec::new();
    for ((name, _), _) in &pending {
        if !sections.contains(name) {
            sections.push(name.clone());
        }
    }
    for name in sections {
        let header = section_name(exited, &name).unwrap_or(name.clone());
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push(format!("[{header}]"));
        for (key, line) in &pending {
            if key.0 == name {
                out.push(line.clone());
            }
        }
    }
    let mut text = out.join("\n");
    text.push('\n');
    Some(text)
}

impl SettingsWriteBack {
    /// After Snes9x exits: keeps the settings changed during the session in
    /// the person's own file (copied first). Returns how many lines changed.
    pub fn apply(&self) -> Result<usize, String> {
        if self.user.as_os_str().is_empty() {
            return Ok(0);
        }
        let exited = read_user_config(&self.private)?;
        let user = read_user_config(&self.user)?;
        let Some(merged) = merged_settings(&user, &self.launched, &exited) else {
            return Ok(0);
        };
        let count = merged
            .lines()
            .zip(user.lines().chain(std::iter::repeat("")))
            .filter(|(a, b)| a != b)
            .count();
        if fs::symlink_metadata(&self.user).is_ok() {
            private_dir(&self.backups)?;
            let seconds = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default();
            let name = self.user.file_name().unwrap_or_default().to_string_lossy();
            let backup = crate::save_library::preserve::unused(
                &self.backups,
                &format!("{seconds}-{name}"),
                "",
            );
            write_private(&backup, user.as_bytes())?;
        } else if let Some(parent) = self.user.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
        }
        replace_keeping_mode(&self.user, merged.as_bytes())?;
        Ok(count)
    }
}

/// Replaces the person's own file in one step, keeping its permissions.
fn replace_keeping_mode(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o777)
        .unwrap_or(0o600);
    replace_private(path, bytes)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("Could not set {}: {error}", path.display()))
}

#[cfg(test)]
#[path = "snes9x_saves/tests.rs"]
mod tests;
