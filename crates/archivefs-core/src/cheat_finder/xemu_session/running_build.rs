//! Which build of xemu a standalone session is really running.
//!
//! The file EmuWiz starts is not always the emulator: it can be a wrapper
//! script, or an AppImage that unpacks and starts the program inside it. A
//! remembered check must belong to the emulator itself, so the build is
//! taken from the running program: the process that opened the session's
//! monitor socket, as the kernel names it, and the program file that
//! process is executing. The file that was started is part of the identity
//! too, so a changed AppImage or wrapper is a new build as well.
//!
//! When any part cannot be established there is no identity, and the caller
//! treats the build as unchecked every time.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// No emulator program is anywhere near this size; a larger file is not
/// read to the end.
const MAX_PROGRAM: u64 = 2 * 1024 * 1024 * 1024;

/// The process at the other end of `monitor`: the one that opened the
/// socket the session connected to. `None` when the kernel names none.
pub(super) fn peer_process(monitor: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is a properly sized, writable `ucred`, `len` holds its
    // size, and the descriptor is open for the life of `monitor`.
    let answered = unsafe {
        libc::getsockopt(
            monitor.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &raw mut len,
        )
    };
    if answered != 0 || len as usize != std::mem::size_of::<libc::ucred>() {
        return None;
    }
    u32::try_from(cred.pid).ok().filter(|pid| *pid > 0)
}

/// The build `process` is running, having been started through `started`:
/// one id for the pair (the program the process executes, the file EmuWiz
/// started). `None` when either cannot be read, or when the process is no
/// longer running that program once it has been read.
pub(super) fn running_build(process: u32, started: &Path) -> Option<String> {
    build_under(Path::new("/proc"), process, started)
}

fn build_under(proc_root: &Path, process: u32, started: &Path) -> Option<String> {
    let link: PathBuf = proc_root.join(process.to_string()).join("exe");
    // Opened through the process's own link: the program it is executing,
    // even when the file at that path has since been replaced.
    let program = File::open(&link).ok()?;
    let before = program.metadata().ok()?;
    let program_id = sha256_of(program)?;
    // Still the same process running the same program: not another process
    // that was given the number meanwhile.
    let after = std::fs::metadata(&link).ok()?;
    if (before.dev(), before.ino()) != (after.dev(), after.ino()) {
        return None;
    }
    let started_id = sha256_of(File::open(started).ok()?)?;
    let mut both = Sha256::new();
    both.update(b"emuwiz xemu build 2\n");
    both.update(program_id.as_bytes());
    both.update(b"\n");
    both.update(started_id.as_bytes());
    Some(hex(&both.finalize()))
}

fn sha256_of(file: File) -> Option<String> {
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut sha = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut limited = file.take(MAX_PROGRAM + 1);
    let mut total = 0u64;
    loop {
        let n = limited.read(&mut buffer).ok()?;
        if n == 0 {
            break;
        }
        total += n as u64;
        sha.update(&buffer[..n]);
    }
    (total <= MAX_PROGRAM).then(|| hex(&sha.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A pretend `/proc` in which process 7 executes `program`.
    fn pretend(root: &Path, program: &Path) {
        let dir = root.join("7");
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join("exe"));
        std::os::unix::fs::symlink(program, dir.join("exe")).unwrap();
    }

    #[test]
    fn an_emulator_updated_behind_an_unchanged_launcher_is_another_build() {
        let tmp = tempfile::tempdir().unwrap();
        let launcher = tmp.path().join("xemu");
        std::fs::write(&launcher, "#!/bin/sh\nexec /opt/xemu/xemu \"$@\"\n").unwrap();
        let old = tmp.path().join("xemu-old");
        let new = tmp.path().join("xemu-new");
        std::fs::write(&old, b"the emulator, as first installed").unwrap();
        std::fs::write(&new, b"the emulator, after its update").unwrap();
        let proc_root = tmp.path().join("proc");

        pretend(&proc_root, &old);
        let first = build_under(&proc_root, 7, &launcher).unwrap();
        assert_eq!(first.len(), 64);
        assert_eq!(build_under(&proc_root, 7, &launcher).unwrap(), first);

        // The launcher is byte for byte the same; only the emulator changed.
        pretend(&proc_root, &new);
        let second = build_under(&proc_root, 7, &launcher).unwrap();
        assert_ne!(second, first);
    }

    #[test]
    fn a_changed_launcher_or_appimage_is_another_build_too() {
        let tmp = tempfile::tempdir().unwrap();
        let program = tmp.path().join("program");
        std::fs::write(&program, b"the emulator").unwrap();
        let proc_root = tmp.path().join("proc");
        pretend(&proc_root, &program);
        let started = tmp.path().join("Xemu.AppImage");
        std::fs::write(&started, b"one release").unwrap();
        let first = build_under(&proc_root, 7, &started).unwrap();
        std::fs::write(&started, b"the next release").unwrap();
        assert_ne!(build_under(&proc_root, 7, &started).unwrap(), first);
    }

    #[test]
    fn what_cannot_be_read_has_no_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let program = tmp.path().join("program");
        std::fs::write(&program, b"the emulator").unwrap();
        let proc_root = tmp.path().join("proc");
        pretend(&proc_root, &program);
        // No such process.
        assert_eq!(build_under(&proc_root, 8, &program), None);
        // The started file is gone.
        assert_eq!(build_under(&proc_root, 7, &tmp.path().join("gone")), None);
        // The process's program is not a file that can be read.
        pretend(&proc_root, tmp.path());
        assert_eq!(build_under(&proc_root, 7, &program), None);
    }

    #[test]
    fn the_process_that_opened_the_socket_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("monitor");
        let _listener = UnixListener::bind(&path).unwrap();
        let stream = UnixStream::connect(&path).unwrap();
        assert_eq!(peer_process(&stream), Some(std::process::id()));
        // And this very test program can be identified through it.
        let this = std::env::current_exe().unwrap();
        assert!(running_build(std::process::id(), &this).is_some());
    }
}
