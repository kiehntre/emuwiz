//! How a Cheat Finder session starts xemu: the emulator-specific part of a
//! standalone session (`standalone.rs` owns the folder, the process and the
//! close).
//!
//! The player's Xbox hard-disk image holds their saves. A session plays
//! from it without ever changing it. Measured 2026-12-04: an unprotected
//! run changes the image; both ways below leave it byte-identical and run
//! from a read-only file.
//!
//! - With QEMU's own `qemu-img` installed, the session's disk is a new
//!   overlay file in the session folder with the player's image as its
//!   read-only base. Everything the game saves is in the overlay, so the
//!   progress of the session can be kept afterwards: `progress` merges it
//!   into a complete new image, has `qemu-img` check and compare it, and
//!   offers that file. Putting it in the place of the player's image is
//!   never done here: that is the caller's verified backup-and-replace.
//! - Without `qemu-img`, xemu is started with `-snapshot`: every disk write
//!   goes to a temporary file that is gone when xemu closes. Nothing can
//!   be kept, and the session says so.
//!
//! The installed xemu is often a Flatpak, whose own permissions give it the
//! whole home folder and every device. A session then starts it with only
//! what it needs (measured on app.xemu.xemu 0.8.136, 2026-12-04): `HOME` in
//! the session folder, no host and no home, the session folder read-write,
//! the game and the disk image read-only, no devices but the GPU. Before
//! xemu itself starts, a shell in that same sandbox proves the profile in
//! use is the session's, the real one is not there, and the disk image
//! cannot be written; anything else refuses.
//!
//! A fresh game runs the same way over the xemu project's blank formatted
//! image, when EmuWiz has it. The small firmware and settings files are
//! copied in. No disk-image code of EmuWiz's own: only `qemu-img`.

use std::ffi::OsString;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use archivefs_memscan::MemoryBackend;

use super::standalone::{LaunchPlan, Progress, SaveChoice, StandaloneEmulator, bring_copy};
use super::xemu_backend::{FRAME_NOTE, RETAIL_RAM, UPGRADED_RAM, XemuBackend};
use super::xemu_qmp::Qmp;

/// Said when a fresh game is asked for and EmuWiz has no blank disk.
pub const NO_FRESH_START: &str = "An Xbox only starts from a formatted hard disk, and EmuWiz does \
                                  not have the blank one from the xemu project yet, so a fresh \
                                  start is not available. The session can use your own hard disk \
                                  instead: it is only read, never changed";
/// Said when the session runs without `qemu-img`.
pub const NO_KEEPING: &str = "Progress made in this session cannot be kept: that needs QEMU's \
                              qemu-img tool, which was not found. Your own hard disk is not \
                              changed";
/// The label of the one thing an Xbox session can keep.
pub const DISK_LABEL: &str = "Xbox hard disk (every saved game on it)";

const SETTINGS: &str = "xemu.toml";
const MONITOR: &str = "xemu-monitor.sock";
const OVERLAY: &str = "xbox-hdd-session.qcow2";
const MERGED: &str = "xbox-hdd-kept";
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

/// What a disk image is, as `qemu-img` names it. Read from the file's own
/// first bytes here, never guessed by the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskFormat {
    Qcow2,
    Raw,
}

impl DiskFormat {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Qcow2 => "qcow2",
            Self::Raw => "raw",
        }
    }
}

/// The disk-image steps a session needs. All of them are `qemu-img`'s.
pub trait DiskTool {
    /// A new overlay at `overlay` whose read-only base is `base`.
    fn overlay(&self, base: &Path, format: DiskFormat, overlay: &Path) -> Result<(), String>;
    /// A complete new image at `merged` holding the base with the overlay's
    /// changes.
    fn merge(&self, overlay: &Path, format: DiskFormat, merged: &Path) -> Result<(), String>;
    /// Whether `image` is consistent.
    fn check(&self, image: &Path, format: DiskFormat) -> Result<(), String>;
    /// Whether two images hold the same disk.
    fn same(&self, one: &Path, other: &Path) -> Result<bool, String>;
}

/// `qemu-img`, run with nothing inherited but a path to find it by.
#[derive(Debug, Clone)]
pub struct QemuImg {
    pub program: PathBuf,
}

impl QemuImg {
    fn run(&self, arguments: &[&std::ffi::OsStr]) -> Result<std::process::Output, String> {
        std::process::Command::new(&self.program)
            .args(arguments)
            .env_clear()
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("{}: {e}", self.program.display()))
    }

    fn done(&self, arguments: &[&std::ffi::OsStr]) -> Result<(), String> {
        let output = self.run(arguments)?;
        if output.status.success() {
            return Ok(());
        }
        Err(format!(
            "qemu-img: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

impl DiskTool for QemuImg {
    fn overlay(&self, base: &Path, format: DiskFormat, overlay: &Path) -> Result<(), String> {
        let (base, overlay) = (named(base)?, named(overlay)?);
        self.done(&[
            "create".as_ref(),
            "-q".as_ref(),
            "-f".as_ref(),
            "qcow2".as_ref(),
            "-F".as_ref(),
            format.name().as_ref(),
            "-b".as_ref(),
            base.as_os_str(),
            overlay.as_os_str(),
        ])
    }

    fn merge(&self, overlay: &Path, format: DiskFormat, merged: &Path) -> Result<(), String> {
        let (overlay, merged) = (named(overlay)?, named(merged)?);
        self.done(&[
            "convert".as_ref(),
            "-q".as_ref(),
            "-f".as_ref(),
            "qcow2".as_ref(),
            "-O".as_ref(),
            format.name().as_ref(),
            overlay.as_os_str(),
            merged.as_os_str(),
        ])
    }

    fn check(&self, image: &Path, format: DiskFormat) -> Result<(), String> {
        if format == DiskFormat::Raw {
            // A raw image has no structure of its own to check.
            return Ok(());
        }
        let image = named(image)?;
        self.done(&[
            "check".as_ref(),
            "-q".as_ref(),
            "-f".as_ref(),
            "qcow2".as_ref(),
            image.as_os_str(),
        ])
    }

    fn same(&self, one: &Path, other: &Path) -> Result<bool, String> {
        let (one, other) = (named(one)?, named(other)?);
        let output = self.run(&[
            "compare".as_ref(),
            "-q".as_ref(),
            one.as_os_str(),
            other.as_os_str(),
        ])?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(format!(
                "qemu-img: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )),
        }
    }
}

/// A file name `qemu-img` takes as a plain file: absolute, so it is never
/// read as an option or as one of the tool's `protocol:` names.
fn named(path: &Path) -> Result<&Path, String> {
    if path.is_absolute() {
        return Ok(path);
    }
    Err(format!("{} is not a full path", path.display()))
}

/// What `image` is, from its first bytes.
fn format_of(image: &Path) -> Result<DiskFormat, String> {
    use std::io::Read as _;
    let told = |e: std::io::Error| format!("{}: {e}", image.display());
    let mut open = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(image)
        .map_err(told)?;
    if !open.metadata().map_err(told)?.is_file() {
        return Err(format!("{} is not a plain file", image.display()));
    }
    let mut magic = [0u8; 4];
    Ok(match open.read_exact(&mut magic) {
        Ok(()) if &magic == b"QFI\xfb" => DiskFormat::Qcow2,
        _ => DiskFormat::Raw,
    })
}

/// A file as it was when the session started: the same file, unchanged,
/// only while all of these still match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    device: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
}

fn seen(file: &Path) -> Result<Seen, String> {
    let about = std::fs::symlink_metadata(file).map_err(|e| format!("{}: {e}", file.display()))?;
    if !about.is_file() {
        return Err(format!("{} is not a plain file", file.display()));
    }
    Ok(Seen {
        device: about.dev(),
        inode: about.ino(),
        len: about.len(),
        modified: (about.mtime(), about.mtime_nsec()),
    })
}

/// The disk a running session plays on.
#[derive(Debug, Clone)]
struct SessionDisk {
    overlay: PathBuf,
    format: DiskFormat,
    /// The player's image and what it was at the start; `None` for a fresh
    /// game, which has nothing of the player's to replace.
    players: Option<(PathBuf, Seen)>,
}

/// xemu installed as a Flatpak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flatpak {
    /// The `flatpak` program.
    pub program: PathBuf,
    /// For example `app.xemu.xemu`.
    pub app_id: String,
    /// The installation the app is in (`~/.local/share/flatpak`), which
    /// `flatpak` must be told once `HOME` is the session's.
    pub user_dir: PathBuf,
    /// The player's real home, which must not be there inside.
    pub real_home: PathBuf,
}

/// xemu, for one game.
pub struct XemuEmulator {
    /// The xemu program. Not used when `flatpak` is set.
    pub executable: PathBuf,
    /// Set when the installed xemu is a Flatpak.
    pub flatpak: Option<Flatpak>,
    pub files: XemuFiles,
    /// `RETAIL_RAM` or `UPGRADED_RAM`.
    pub ram: u64,
    /// The XBE title id EmuWiz verified for the game.
    pub expected_title_id: u32,
    /// `qemu-img`, when it is installed.
    pub disk_tool: Option<Box<dyn DiskTool>>,
    /// The xemu project's blank formatted hard disk, when EmuWiz has it.
    pub blank_hard_disk: Option<PathBuf>,
    disk: Option<SessionDisk>,
    notes: Vec<String>,
}

impl XemuEmulator {
    pub fn new(executable: PathBuf, files: XemuFiles, ram: u64, expected_title_id: u32) -> Self {
        Self {
            executable,
            files,
            ram,
            expected_title_id,
            flatpak: None,
            disk_tool: None,
            blank_hard_disk: None,
            disk: None,
            notes: Vec::new(),
        }
    }

    /// What the player must be told about this session, in plain words:
    /// how searches work on xemu, why nothing can be kept, why a kept disk
    /// was not offered. (Becomes the shared trait's method of this name.)
    pub fn notes(&self) -> Vec<String> {
        let mut notes = vec![FRAME_NOTE.to_string()];
        notes.extend(self.notes.iter().cloned());
        notes
    }

    /// The ways a session can start: a fresh game only when EmuWiz has the
    /// blank disk. (Becomes the shared trait's method of this name.)
    pub fn save_choices(&self) -> Vec<SaveChoice> {
        let mut choices = vec![SaveChoice::PlayersCopies];
        if self.blank_hard_disk.is_some() {
            choices.push(SaveChoice::Fresh);
        }
        choices
    }
}

impl StandaloneEmulator for XemuEmulator {
    type Backend = XemuBackend<UnixStream>;

    fn prepare(
        &mut self,
        scratch: &Path,
        content: &Path,
        saves: SaveChoice,
    ) -> Result<LaunchPlan, String> {
        let megabytes = match self.ram {
            RETAIL_RAM => 64,
            UPGRADED_RAM => 128,
            other => return Err(format!("{other} bytes is not an Xbox memory size")),
        };
        let base = match saves {
            SaveChoice::PlayersCopies => self.files.hard_disk.clone(),
            SaveChoice::Fresh => self.blank_hard_disk.clone().ok_or(NO_FRESH_START)?,
        };
        let was = seen(&base)?;
        let bootrom = bring_copy(&self.files.bootrom, scratch, "bootrom.bin")?;
        let flashrom = bring_copy(&self.files.flashrom, scratch, "flashrom.bin")?;
        let eeprom = bring_copy(&self.files.eeprom, scratch, "eeprom.bin")?;
        let mut arguments: Vec<OsString> = Vec::new();
        let mut environment = Vec::new();
        let disk = match &self.disk_tool {
            Some(tool) => {
                let overlay = scratch.join(OVERLAY);
                if std::fs::symlink_metadata(&overlay).is_ok() {
                    return Err(format!("{} is already there", overlay.display()));
                }
                let format = format_of(&base)?;
                tool.overlay(&base, format, &overlay)?;
                self.disk = Some(SessionDisk {
                    overlay: overlay.clone(),
                    format,
                    players: (saves == SaveChoice::PlayersCopies).then(|| (base.clone(), was)),
                });
                overlay
            }
            None => {
                // Every disk write goes to a temporary file in the
                // session's folder: the image is only read.
                arguments.push("-snapshot".into());
                environment.push(("TMPDIR".into(), scratch.into()));
                self.notes.push(NO_KEEPING.into());
                base.clone()
            }
        };
        let settings = format!(
            "[general]\nshow_welcome = false\n\n[general.updates]\ncheck = false\n\n[sys]\n\
             mem_limit = '{megabytes}'\n\n[sys.files]\nbootrom_path = {}\nflashrom_path = {}\n\
             eeprom_path = {}\nhdd_path = {}\n",
            quoted(&bootrom)?,
            quoted(&flashrom)?,
            quoted(&eeprom)?,
            quoted(&disk)?,
        );
        let settings_file = scratch.join(SETTINGS);
        write_new(&settings_file, settings.as_bytes())?;
        let monitor = scratch.join(MONITOR);
        let mut socket = OsString::from("unix:");
        socket.push(option_value(&monitor)?);
        socket.push(",server=on,wait=off");
        let mut all: Vec<OsString> = vec![
            "-config_path".into(),
            settings_file.into(),
            "-dvd_path".into(),
            content.into(),
        ];
        all.append(&mut arguments);
        all.extend(["-qmp".into(), socket]);
        let Some(flatpak) = &self.flatpak else {
            return Ok(LaunchPlan {
                program: self.executable.clone(),
                arguments: all,
                environment,
                sockets: vec![monitor],
            });
        };
        let limits = flatpak.limits(scratch, &[content, &base])?;
        flatpak.prove(scratch, &limits, &base)?;
        let mut arguments = limits;
        arguments.push(flatpak.app_id.clone().into());
        arguments.append(&mut all);
        environment.push(("FLATPAK_USER_DIR".into(), flatpak.user_dir.clone().into()));
        Ok(LaunchPlan {
            program: flatpak.program.clone(),
            arguments,
            environment,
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

    /// The hard disk as the session left it, as one complete, checked new
    /// image, offered in place of the player's. Offered only when the
    /// player's image is still exactly the one the session started from,
    /// something was saved, and `qemu-img` vouches for the new image;
    /// otherwise nothing is offered and `notes` says why.
    fn progress(&mut self, scratch: &Path) -> Vec<Progress> {
        match self.kept_disk(scratch) {
            Ok(Some(progress)) => vec![progress],
            Ok(None) => Vec::new(),
            Err(why) => {
                self.notes.push(format!(
                    "The progress made in this session cannot be kept: {why}. Your own hard \
                     disk is not changed"
                ));
                Vec::new()
            }
        }
    }

    fn ask_to_quit(&mut self, backend: &mut Self::Backend) -> Result<(), String> {
        backend.quit().map_err(|e| e.to_string())
    }
}

impl XemuEmulator {
    fn kept_disk(&mut self, scratch: &Path) -> Result<Option<Progress>, String> {
        let (Some(tool), Some(disk)) = (&self.disk_tool, &self.disk) else {
            return Ok(None);
        };
        let Some((players, was)) = &disk.players else {
            return Ok(None);
        };
        if seen(players)? != *was {
            return Err(
                "your hard disk was changed by something else while the session ran".into(),
            );
        }
        if tool.same(players, &disk.overlay)? {
            // Nothing was saved to the disk.
            return Ok(None);
        }
        let merged = scratch.join(format!("{MERGED}.{}", disk.format.name()));
        if std::fs::symlink_metadata(&merged).is_ok() {
            return Err(format!("{} is already there", merged.display()));
        }
        tool.merge(&disk.overlay, disk.format, &merged)?;
        tool.check(&merged, disk.format)?;
        if !tool.same(&disk.overlay, &merged)? {
            return Err("the new disk image does not match what the session played on".into());
        }
        if seen(players)? != *was {
            return Err(
                "your hard disk was changed by something else while the session ran".into(),
            );
        }
        Ok(Some(Progress {
            session_file: merged,
            original: players.clone(),
            label: DISK_LABEL.into(),
        }))
    }
}

/// Written by the proof into the profile the sandbox says is its own.
const PROOF_MARKER: &str = "emuwiz-session-proof";

impl Flatpak {
    /// `flatpak run` with only what a session needs: nothing of the host
    /// or the home, the session folder, and `read_only` files to read.
    fn limits(&self, scratch: &Path, read_only: &[&Path]) -> Result<Vec<OsString>, String> {
        let mut arguments: Vec<OsString> = vec![
            "run".into(),
            "--user".into(),
            "--nofilesystem=host:reset".into(),
            "--nofilesystem=home".into(),
            "--nodevice=all".into(),
            "--device=dri".into(),
            "--unshare=network".into(),
        ];
        let mut grant = |path: &Path, suffix: &str| {
            let text = path
                .to_str()
                .filter(|text| path.is_absolute() && !text.contains([':', ',', ';']))
                .ok_or_else(|| format!("{} cannot be given to Flatpak by name", path.display()))?;
            arguments.push(format!("--filesystem={text}{suffix}").into());
            Ok::<(), String>(())
        };
        grant(scratch, "")?;
        for path in read_only {
            grant(path, ":ro")?;
        }
        Ok(arguments)
    }

    /// Runs a shell in the very sandbox xemu will get and refuses unless:
    /// the profile it would use is inside the session folder (a marker
    /// written there from inside is found there from outside), the real
    /// home's copy of the profile is not there, there are no input
    /// devices, and the disk image cannot be opened for writing.
    fn prove(&self, scratch: &Path, limits: &[OsString], disk: &Path) -> Result<(), String> {
        let home = scratch.join("home");
        let real = self.real_home.join(".var/app").join(&self.app_id);
        let script = "set -u; : > \"$XDG_CONFIG_HOME/$1\" || exit 11; [ -e \"$2\" ] && exit 12; \
                      [ -e /dev/input ] && exit 13; ( : >> \"$3\" ) 2>/dev/null && exit 14; \
                      printf 'profile %s\\n' \"$XDG_CONFIG_HOME\"";
        let output = std::process::Command::new(&self.program)
            .args(limits)
            .arg("--command=sh")
            .arg(&self.app_id)
            .args(["-c", script, "sh", PROOF_MARKER])
            .arg(&real)
            .arg(disk)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("FLATPAK_USER_DIR", &self.user_dir)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("{}: {e}", self.program.display()))?;
        let refused = |why: &str| {
            Err(format!(
                "xemu's sandbox could not be proved safe ({why}), so the game was not started"
            ))
        };
        match output.status.code() {
            Some(0) => {}
            Some(11) => return refused("its profile folder cannot be written"),
            Some(12) => return refused("your real xemu profile is reachable from inside"),
            Some(13) => return refused("input devices are reachable from inside"),
            Some(14) => return refused("your hard disk can be written from inside"),
            _ => return refused(String::from_utf8_lossy(&output.stderr).trim()),
        }
        let said = String::from_utf8_lossy(&output.stdout);
        let profile = said
            .lines()
            .find_map(|line| line.strip_prefix("profile "))
            .map(PathBuf::from);
        match profile {
            Some(profile)
                if profile.starts_with(&home)
                    && std::fs::symlink_metadata(profile.join(PROOF_MARKER)).is_ok() =>
            {
                Ok(())
            }
            _ => refused("the profile it uses is not the session's"),
        }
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
