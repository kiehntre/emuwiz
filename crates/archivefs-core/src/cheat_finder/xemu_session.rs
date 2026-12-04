//! How a Cheat Finder session starts xemu: the emulator-specific part of a
//! standalone session (`standalone.rs` owns the folder, the process and the
//! close).
//!
//! The player's Xbox hard-disk image holds their saves. A session plays
//! from it without ever changing it: xemu is started with QEMU's
//! `-snapshot`, which sends every disk write to a temporary file (kept in
//! the session's folder through `TMPDIR`) and opens the image read-only.
//! Measured 2026-12-04: an unprotected run changes the image; a
//! `-snapshot` run leaves it byte-identical, and runs from a read-only
//! file. The small firmware and settings files are copied in.

use std::ffi::OsString;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use archivefs_memscan::MemoryBackend;

use super::standalone::{LaunchPlan, SaveChoice, StandaloneEmulator, bring_copy};
use super::xemu_backend::{RETAIL_RAM, UPGRADED_RAM, XemuBackend};
use super::xemu_qmp::Qmp;

/// Said when a fresh game is asked for.
pub const NO_FRESH_START: &str = "An Xbox only starts from a formatted hard disk, and EmuWiz has \
                                  no blank one, so a fresh start is not available for xemu. The \
                                  session can use your own hard disk instead: it is only read, \
                                  never changed";

const SETTINGS: &str = "xemu.toml";
const MONITOR: &str = "xemu-monitor.sock";
/// The longest one monitor answer may take (a full copy of RAM took 0.14 s).
const ANSWER: Duration = Duration::from_secs(10);

/// The player's xemu files, as their own settings name them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XemuFiles {
    pub bootrom: PathBuf,
    pub flashrom: PathBuf,
    pub eeprom: PathBuf,
    pub hard_disk: PathBuf,
}

/// xemu, for one game.
#[derive(Debug, Clone)]
pub struct XemuEmulator {
    pub executable: PathBuf,
    pub files: XemuFiles,
    /// `RETAIL_RAM` or `UPGRADED_RAM`.
    pub ram: u64,
    /// The XBE title id EmuWiz verified for the game.
    pub expected_title_id: u32,
}

impl StandaloneEmulator for XemuEmulator {
    type Backend = XemuBackend<UnixStream>;

    fn prepare(
        &mut self,
        scratch: &Path,
        content: &Path,
        saves: SaveChoice,
    ) -> Result<LaunchPlan, String> {
        if saves == SaveChoice::Fresh {
            return Err(NO_FRESH_START.into());
        }
        let megabytes = match self.ram {
            RETAIL_RAM => 64,
            UPGRADED_RAM => 128,
            other => return Err(format!("{other} bytes is not an Xbox memory size")),
        };
        let disk = std::fs::symlink_metadata(&self.files.hard_disk)
            .map_err(|e| format!("{}: {e}", self.files.hard_disk.display()))?;
        if !disk.is_file() {
            return Err(format!(
                "{} is not a plain file",
                self.files.hard_disk.display()
            ));
        }
        let bootrom = bring_copy(&self.files.bootrom, scratch, "bootrom.bin")?;
        let flashrom = bring_copy(&self.files.flashrom, scratch, "flashrom.bin")?;
        let eeprom = bring_copy(&self.files.eeprom, scratch, "eeprom.bin")?;
        let settings = format!(
            "[general]\nshow_welcome = false\n\n[general.updates]\ncheck = false\n\n[sys]\n\
             mem_limit = '{megabytes}'\n\n[sys.files]\nbootrom_path = {}\nflashrom_path = {}\n\
             eeprom_path = {}\nhdd_path = {}\n",
            quoted(&bootrom)?,
            quoted(&flashrom)?,
            quoted(&eeprom)?,
            quoted(&self.files.hard_disk)?,
        );
        let settings_file = scratch.join(SETTINGS);
        write_new(&settings_file, settings.as_bytes())?;
        let monitor = scratch.join(MONITOR);
        let mut socket = OsString::from("unix:");
        socket.push(option_value(&monitor)?);
        socket.push(",server=on,wait=off");
        Ok(LaunchPlan {
            program: self.executable.clone(),
            arguments: vec![
                "-config_path".into(),
                settings_file.into(),
                "-dvd_path".into(),
                content.into(),
                // Every disk write goes to a temporary file: the player's
                // hard disk is only read.
                "-snapshot".into(),
                "-qmp".into(),
                socket,
            ],
            // Where `-snapshot` keeps that temporary file.
            environment: vec![("TMPDIR".into(), scratch.into())],
            sockets: vec![monitor],
        })
    }

    /// Ready once the monitor answers and the game that was started is the
    /// one loaded; until then (xemu still starting, the game still loading)
    /// it is "not yet".
    fn connect(&mut self, scratch: &Path, _deadline: Instant) -> Result<Self::Backend, String> {
        let told = |e: std::io::Error| format!("xemu's monitor: {e}");
        let stream = UnixStream::connect(scratch.join(MONITOR)).map_err(told)?;
        stream.set_read_timeout(Some(ANSWER)).map_err(told)?;
        stream.set_write_timeout(Some(ANSWER)).map_err(told)?;
        let qmp = Qmp::connect(stream).map_err(|e| e.to_string())?;
        let mut backend = XemuBackend::new(qmp, scratch, self.ram, self.expected_title_id)
            .map_err(|e| e.to_string())?;
        backend.probe().map_err(|e| e.to_string())?;
        Ok(backend)
    }

    fn ask_to_quit(&mut self, backend: &mut Self::Backend) -> Result<(), String> {
        backend.quit().map_err(|e| e.to_string())
    }
}

/// `path` as a TOML literal string. A path such a string cannot hold
/// refuses, rather than being written some other way.
fn quoted(path: &Path) -> Result<String, String> {
    match path.to_str() {
        Some(text) if !text.contains('\'') && !text.chars().any(char::is_control) => {
            Ok(format!("'{text}'"))
        }
        _ => Err(format!(
            "{} has a name xemu's settings cannot hold",
            path.display()
        )),
    }
}

/// `path` inside a QEMU option, where a comma ends the value unless doubled.
fn option_value(path: &Path) -> Result<String, String> {
    path.to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .map(|text| text.replace(',', ",,"))
        .ok_or_else(|| format!("{} has a name xemu cannot be given", path.display()))
}

/// A new file of the session's own; never over one already there.
fn write_new(file: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(file)
        .and_then(|mut new| new.write_all(bytes))
        .map_err(|e| format!("{}: {e}", file.display()))
}

#[cfg(test)]
mod tests;
