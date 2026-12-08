//! A file's SHA-256, kept with the identity of the open file it was read
//! from, so an unchanged file is not read in full again before a launch.
//!
//! The evidence is the pair (SHA-256, identity), where the identity is the
//! device, inode, length, modification time and status-change time taken
//! with `fstat` from the SAME descriptor the bytes were read from. A later
//! check opens the file afresh (no-follow, as its caller always did), takes
//! `fstat` of that descriptor, and reuses the SHA-256 only when all five
//! fields are equal. Any difference, and anything this module cannot vouch
//! for, is hashed in full exactly as before; callers compare the result as
//! they always did, so a changed file is refused the same way.
//!
//! Evidence is kept only when it can be trusted:
//!
//! - the file is on a local filesystem with real inodes and timestamps (a
//!   short allowlist; a FUSE, network or unknown filesystem is always
//!   hashed again);
//! - both timestamps are known, and the file had been left alone for
//!   [`SETTLE`] before the read began. A write that lands in the same
//!   timestamp tick as an earlier one can leave every field equal (seen in
//!   testing: a same-size replacement that reused the inode), so a file
//!   touched that recently is hashed every time until it has settled;
//! - the identity was the same before and after the read.
//!
//! The status-change time cannot be set back by a program, which is what
//! makes an equal identity mean "not written since". Nothing is stored on
//! disk: the evidence lives for this run of EmuWiz only.
//!
//! The five fields are the same ones the stalled-storage work's `FileState`
//! records; when that lands the two should become one type.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use super::process_spawn::CapturedFileIdentity;

/// How long a file must have been left alone before its hash is kept.
const SETTLE: Duration = Duration::from_secs(2);
/// The most files evidence is kept for; past it the store starts again.
const MAX_ENTRIES: usize = 64;

/// Filesystems whose inode numbers and timestamps are the kernel's own.
const LOCAL_FILESYSTEMS: [i64; 6] = [
    0xEF53,      // ext2/3/4
    0x5846_5342, // xfs
    0x9123_683E, // btrfs
    0x0102_1994, // tmpfs
    0x2FC1_2FC1, // zfs
    0xF2F5_2010, // f2fs
];

/// By (device, inode): the identity a file had when it was read in full,
/// and the SHA-256 that read gave.
type Evidence = HashMap<(u64, u64), (CapturedFileIdentity, [u8; 32])>;

static EVIDENCE: Mutex<Option<Evidence>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    /// Full reads made on this thread, for tests to count.
    static FULL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Replaces [`SETTLE`] on this thread, so a test need not wait.
    static TEST_SETTLE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// How many files this thread has read in full since the last call.
#[cfg(test)]
pub(crate) fn take_full_reads() -> usize {
    FULL_READS.with(|count| count.replace(0))
}

/// Treats files as settled after `settle` on this thread (tests only).
#[cfg(test)]
pub(crate) fn set_test_settle(settle: Option<Duration>) {
    TEST_SETTLE.with(|value| value.set(settle));
}

fn settle() -> Duration {
    #[cfg(test)]
    if let Some(settle) = TEST_SETTLE.with(std::cell::Cell::get) {
        return settle;
    }
    SETTLE
}

fn on_local_filesystem(file: &File) -> bool {
    // SAFETY: the descriptor is open for the life of `file`, and `stats` is
    // a properly sized, writable buffer for `fstatfs`.
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(file.as_raw_fd(), &mut stats) } != 0 {
        return false;
    }
    // The field's integer type differs between platforms.
    #[allow(clippy::unnecessary_cast)]
    let kind = stats.f_type as i64;
    LOCAL_FILESYSTEMS.contains(&kind)
}

/// Left alone for the settle time before `started`, with both times known.
fn settled(identity: &CapturedFileIdentity, started: SystemTime) -> bool {
    let quiet = |time: Option<SystemTime>| {
        time.and_then(|time| time.checked_add(settle()))
            .is_some_and(|until| until <= started)
    };
    quiet(identity.modified) && quiet(identity.changed)
}

/// The SHA-256 of the `identity.size` bytes of `file`, which the caller has
/// just opened and whose `fstat` gave `identity`. The bytes are read unless
/// this run already read the very same file (all five identity fields
/// equal) and could trust what it saw.
pub(crate) fn sha256_of_open_file(
    file: &mut File,
    identity: CapturedFileIdentity,
) -> io::Result<[u8; 32]> {
    let key = (identity.device, identity.inode);
    if let Ok(evidence) = EVIDENCE.lock()
        && let Some((known, sha256)) = evidence.as_ref().and_then(|map| map.get(&key))
        && *known == identity
    {
        return Ok(*sha256);
    }
    let started = SystemTime::now();
    #[cfg(test)]
    FULL_READS.with(|count| count.set(count.get() + 1));
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut remaining = identity.size;
    while remaining > 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..count])?;
        hash.update(&buffer[..count]);
        remaining -= count as u64;
    }
    let sha256: [u8; 32] = hash.finalize().into();
    let trusted = settled(&identity, started)
        && on_local_filesystem(file)
        && file
            .metadata()
            .is_ok_and(|after| CapturedFileIdentity::capture(&after) == identity);
    if let Ok(mut evidence) = EVIDENCE.lock() {
        let map = evidence.get_or_insert_with(HashMap::new);
        if trusted {
            if map.len() >= MAX_ENTRIES {
                map.clear();
            }
            map.insert(key, (identity, sha256));
        } else {
            // Whatever was known about this file is no longer true.
            map.remove(&key);
        }
    }
    Ok(sha256)
}
