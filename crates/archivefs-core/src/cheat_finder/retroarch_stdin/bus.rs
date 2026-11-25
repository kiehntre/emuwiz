//! A private D-Bus session bus for one finder session.
//!
//! RetroArch 1.21.0 calls GameMode whenever it loads its config, even with
//! `gamemode_enable` off, and GameMode connects to the session bus. With no
//! bus address in the finder's environment, libdbus tries to launch one via
//! X11, and when that fails GameMode passes libdbus a NULL connection, which
//! libdbus aborts on. So each session starts its own bus and gives RetroArch
//! only that address. RetroArch is not given the user's real session bus
//! address; the real socket remains reachable by path outside a sandbox.
//!
//! **Tier A, for the reviewer:**
//! - The daemon is `dbus-daemon`, by absolute path ([`DBUS_DAEMON`]), started
//!   as the session's own child through [`FinderChild::spawn`]: empty
//!   environment, descriptors from 3 up closed at exec.
//! - Its config ([`bus_config`]) is minimal: a session bus that listens only
//!   on one Unix socket, EXTERNAL authentication only, and **no service
//!   directories and no includes**, so nothing can be activated or started
//!   through it. The policy only lets connected clients talk to each other
//!   (send, receive, own names; no eavesdropping). AppArmor mediation is
//!   off for this bus: with it on, the daemon failed to start in 1 of 3
//!   sandbox runs ("Error getting AppArmor context of bus"), and the bus's
//!   only clients are this session's RetroArch.
//! - The socket is `$XDG_RUNTIME_DIR/ewz-<8 hex>/s`, in a per-session
//!   folder this session creates (mode 0700, `mkdir` fails if the name
//!   exists), separate from the scratch root, so a long scratch path never
//!   stops the finder starting. The config file stays in `scratch/bus`.
//!   `XDG_RUNTIME_DIR` must be absolute, a real directory (not a link),
//!   owned by this user and closed to group and others. The socket path
//!   must still fit dbus-daemon's limit ([`MAX_SOCKET_PATH`], 99 bytes,
//!   below the kernel's 107); a longer one is refused.
//! - Cleanup, after the daemon has exited: only the socket `s` (and only if
//!   it is a socket) and then the folder (plain `rmdir`, so it fails if
//!   anything else is in it), and only if the folder is still the one we
//!   created (same device and inode). The session holds the folder open
//!   from creation to cleanup, so its inode cannot be freed and reused by
//!   a replacement folder with the same name. Never a recursive delete. If the
//!   daemon is still running, nothing is removed. A crash of the app
//!   itself can leave the empty folder behind in `XDG_RUNTIME_DIR` (a tmpfs
//!   cleared at logout).
//! - Readiness: the daemon prints its address once it is listening; the
//!   session waits for that line and checks it names our socket.
//! - Stop: one SIGTERM to this child only, through [`FinderChild::stop`]
//!   (no QUIT channel: dbus-daemon has none). Never SIGKILL.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::child::{FinderChild, StopOutcome};

/// The daemon, by absolute path.
pub const DBUS_DAEMON: &str = "/usr/bin/dbus-daemon";

/// Longest socket path dbus-daemon accepts. The kernel's `sun_path` holds
/// 107 bytes plus the final NUL, but libdbus has its own, lower limit: in
/// 1.14.10 a 99-byte path listens and a 100-byte path fails with "Socket
/// name too long" (measured).
pub const MAX_SOCKET_PATH: usize = 99;

/// How long to wait for the daemon to say it is listening.
pub const BUS_START_WAIT: Duration = Duration::from_secs(5);

/// How long to wait after the one SIGTERM.
pub const BUS_TERM_WAIT: Duration = Duration::from_secs(3);

/// Prefix of the per-session socket folder under `XDG_RUNTIME_DIR`.
pub const RUNTIME_PREFIX: &str = "ewz-";

/// The per-session socket folder this session created, identified by
/// device and inode so cleanup never touches a folder put there later.
/// `_held` keeps the folder open so its inode number cannot be reused.
#[derive(Debug)]
pub struct RuntimeFolder {
    pub dir: PathBuf,
    pub socket: PathBuf,
    dev: u64,
    ino: u64,
    _held: File,
}

/// What [`RuntimeFolder::remove`] removed.
#[derive(Debug, PartialEq, Eq)]
pub struct Removed {
    pub socket: bool,
    pub folder: bool,
}

/// Whether `byte` may stand unescaped in a D-Bus address value: letters,
/// digits and `- _ / .` (libdbus also allows `\` and `*`; both are refused
/// here too, to keep paths plain).
fn address_safe(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'/' | b'.')
}

/// `XDG_RUNTIME_DIR` must be absolute, a plain path a D-Bus address can
/// carry, a real directory, ours, and 0700-like.
pub fn check_runtime_dir(runtime: &Path) -> Result<(), String> {
    if let Some(bad) = runtime
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .find(|b| !address_safe(**b))
    {
        return Err(format!(
            "XDG_RUNTIME_DIR {} contains {:?}, which a D-Bus address cannot carry as it is. \
             The finder's bus socket must live under a folder whose path uses only letters, \
             digits, '-', '_', '.' and '/'. Set XDG_RUNTIME_DIR to such a folder (normally \
             /run/user/<your uid>).",
            runtime.display(),
            char::from(*bad)
        ));
    }
    if !runtime.is_absolute() {
        return Err(format!(
            "XDG_RUNTIME_DIR {} is not absolute",
            runtime.display()
        ));
    }
    let meta = fs::symlink_metadata(runtime)
        .map_err(|e| format!("XDG_RUNTIME_DIR {}: {e}", runtime.display()))?;
    if !meta.file_type().is_dir() {
        return Err(format!(
            "XDG_RUNTIME_DIR {} is not a real directory",
            runtime.display()
        ));
    }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if meta.uid() != uid {
        return Err(format!(
            "XDG_RUNTIME_DIR {} is not owned by this user",
            runtime.display()
        ));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(format!(
            "XDG_RUNTIME_DIR {} is open to group or others (mode {:o})",
            runtime.display(),
            meta.mode() & 0o777
        ));
    }
    Ok(())
}

fn random_suffix() -> Result<String, String> {
    let mut bytes = [0u8; 4];
    // SAFETY: getrandom writes at most `bytes.len()` bytes into our buffer.
    let n = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    if n != bytes.len() as isize {
        return Err(format!("getrandom: {}", std::io::Error::last_os_error()));
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Creates `runtime/ewz-<8 hex>` (mode 0700; a name that exists is never
/// reused). Refuses a socket path longer than [`MAX_SOCKET_PATH`] before
/// creating anything.
pub fn create_runtime_folder(runtime: &Path) -> Result<RuntimeFolder, String> {
    check_runtime_dir(runtime)?;
    let len = runtime.join("ewz-00000000/s").as_os_str().len();
    if len > MAX_SOCKET_PATH {
        return Err(format!(
            "the bus socket path under {} would be {len} bytes; dbus-daemon accepts at most {MAX_SOCKET_PATH}",
            runtime.display()
        ));
    }
    for _ in 0..16 {
        let dir = runtime.join(format!("{RUNTIME_PREFIX}{}", random_suffix()?));
        match DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {
                // Open what we just made, refusing a link, and identify it
                // by the open handle rather than by the path.
                let held = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(&dir)
                    .map_err(|e| format!("{}: {e}", dir.display()))?;
                let meta = held
                    .metadata()
                    .map_err(|e| format!("{}: {e}", dir.display()))?;
                return Ok(RuntimeFolder {
                    socket: dir.join("s"),
                    dir,
                    dev: meta.dev(),
                    ino: meta.ino(),
                    _held: held,
                });
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    }
    Err("could not pick an unused bus folder name".into())
}

impl RuntimeFolder {
    /// Removes only what this session created: the socket (if it is a
    /// socket), then the folder if it is empty and still ours.
    pub fn remove(&self) -> Removed {
        let mut removed = Removed {
            socket: false,
            folder: false,
        };
        match fs::symlink_metadata(&self.dir) {
            Ok(m) if m.file_type().is_dir() && m.dev() == self.dev && m.ino() == self.ino => {}
            _ => {
                log::warn!(
                    "cheat finder: bus folder {} is not ours any more; left alone",
                    self.dir.display()
                );
                return removed;
            }
        }
        if let Ok(m) = fs::symlink_metadata(&self.socket)
            && m.file_type().is_socket()
        {
            removed.socket = fs::remove_file(&self.socket).is_ok();
        }
        match fs::remove_dir(&self.dir) {
            Ok(()) => removed.folder = true,
            Err(e) => log::warn!(
                "cheat finder: bus folder {} left in place: {e}",
                self.dir.display()
            ),
        }
        removed
    }
}

fn xml_safe(text: &str) -> bool {
    !text.contains(['<', '>', '&', '"', '\'', '\n', ',', ';', '='])
}

/// The daemon's whole config. No `<servicedir>`, no
/// `<standard_session_servicedirs/>`, no `<includedir>`, no `<include>`.
pub fn bus_config(socket: &Path) -> Result<String, String> {
    let path = socket
        .to_str()
        .ok_or_else(|| format!("{} is not valid text", socket.display()))?;
    if !xml_safe(path) {
        return Err(format!("{path} cannot be written into a bus address"));
    }
    Ok(format!(
        r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={path}</listen>
  <auth>EXTERNAL</auth>
  <apparmor mode="disabled"/>
  <policy context="default">
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#
    ))
}

/// The address RetroArch is given.
pub fn bus_address(socket: &Path) -> String {
    format!("unix:path={}", socket.display())
}

/// Creates the socket folder under `runtime` and writes the config into
/// `scratch/bus` (mode 0700). Returns the config path and the folder.
/// On any error, the folder it created is removed again.
pub fn prepare_bus(scratch: &Path, runtime: &Path) -> Result<(PathBuf, RuntimeFolder), String> {
    let folder = create_runtime_folder(runtime)?;
    let written = (|| {
        let dir = scratch.join("bus");
        DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let config = dir.join("session.conf");
        fs::write(&config, bus_config(&folder.socket)?)
            .map_err(|e| format!("{}: {e}", config.display()))?;
        Ok::<_, String>(config)
    })();
    match written {
        Ok(config) => Ok((config, folder)),
        Err(e) => {
            folder.remove();
            Err(e)
        }
    }
}

/// The session's private bus: its own `dbus-daemon` child.
pub struct PrivateBus {
    child: FinderChild,
    address: String,
    folder: RuntimeFolder,
    stopped: bool,
}

impl PrivateBus {
    /// Starts `daemon` (normally [`DBUS_DAEMON`]) on
    /// `runtime/ewz-<8 hex>/s` and waits until it is listening.
    pub fn start(daemon: &Path, scratch: &Path, runtime: &Path) -> Result<Self, String> {
        let (config, folder) = prepare_bus(scratch, runtime)?;
        let socket = folder.socket.clone();
        let mut config_arg = OsString::from("--config-file=");
        config_arg.push(&config);
        let args = [
            config_arg,
            OsString::from("--nofork"),
            OsString::from("--nopidfile"),
            OsString::from("--print-address=1"),
        ];
        let (mut child, _stdin, stdout) = match FinderChild::spawn(daemon, &args, &[]) {
            Ok(spawned) => spawned,
            Err(e) => {
                // Remove the folder only when no daemon can still be using it.
                if e.may_still_run() {
                    return Err(format!(
                        "could not start {}: {e}; the bus may still be running, so its folder {} \
                         is kept",
                        daemon.display(),
                        folder.dir.display()
                    ));
                }
                folder.remove();
                return Err(format!("could not start {}: {e}", daemon.display()));
            }
        };
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let _ = tx.send(line);
            // Keep draining; it prints nothing more in practice.
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        });
        let expected = bus_address(&socket);
        let printed = rx.recv_timeout(BUS_START_WAIT).unwrap_or_default();
        let printed = printed.trim();
        if !printed.starts_with(&format!("{expected},")) && printed != expected {
            let stop = child.stop(None, Duration::ZERO, BUS_TERM_WAIT);
            let stderr = String::from_utf8_lossy(&child.take_stderr()).into_owned();
            if exited(&stop) {
                folder.remove();
            }
            return Err(format!(
                "the private bus did not start (printed {printed:?}; {stop:?}): {}",
                stderr.trim()
            ));
        }
        Ok(Self {
            child,
            address: expected,
            folder,
            stopped: false,
        })
    }

    /// `unix:path=$XDG_RUNTIME_DIR/ewz-<8 hex>/s`: the only bus address
    /// RetroArch gets.
    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn pid(&self) -> u32 {
        self.child.pid()
    }

    /// The per-session socket folder.
    pub fn folder(&self) -> &Path {
        &self.folder.dir
    }

    /// One SIGTERM to the daemon (our own child), then wait; once it has
    /// exited, remove only our socket and folder.
    pub fn stop(mut self) -> StopOutcome {
        self.stop_and_clean()
    }

    fn stop_and_clean(&mut self) -> StopOutcome {
        self.stopped = true;
        let outcome = self.child.stop(None, Duration::ZERO, BUS_TERM_WAIT);
        if exited(&outcome) {
            let removed = self.folder.remove();
            log::info!("cheat finder: private bus cleanup: {removed:?}");
        } else {
            log::warn!(
                "cheat finder: private bus not confirmed stopped ({outcome:?}); {} left in place",
                self.folder.dir.display()
            );
        }
        outcome
    }
}

impl Drop for PrivateBus {
    /// A bus that was never stopped is stopped and cleaned the same way.
    fn drop(&mut self) {
        if !self.stopped {
            let outcome = self.stop_and_clean();
            log::info!("cheat finder: private bus dropped without stop: {outcome:?}");
        }
    }
}

fn exited(outcome: &StopOutcome) -> bool {
    matches!(
        outcome,
        StopOutcome::AlreadyExited(_) | StopOutcome::ClosedOnQuit(_) | StopOutcome::ForceClosed(_)
    )
}
