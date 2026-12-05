//! Work that a closing EmuWiz waits for however long it takes.
//!
//! When its window closes, EmuWiz ends by itself after a few seconds even
//! if a worker has not come back, so that one waiting for storage that
//! never answers cannot keep a hidden EmuWiz behind. A single database
//! transaction survives that: it rolls back whole. A section that saves in
//! several steps does not, so it takes a hold for exactly its steps and the
//! process is not ended while any hold is out.
//!
//! A scan is neither held nor cut short while it is getting anywhere: it
//! reports each step ([`progress`]), and the exit timer ends the process
//! only when no step has been taken for its bound.
//!
//! One transaction is not cut short either once it has started writing the
//! library file itself ([`unfinished_write`]): a scan large enough to
//! outgrow SQLite's memory writes pages into the database before its
//! commit, under the exclusive lock. Ending the process there leaves a
//! journal that must be played back before anyone can read the library,
//! which EmuWiz deliberately does not do by itself. Such a scan is waited
//! for, however long its storage takes: a hidden EmuWiz, as before there
//! was an exit timer, and never a library that needs repairing by hand.
//!
//! A held section must never wait for game storage: it would bring back the
//! EmuWiz that never ends. Only configuration and library database writes
//! on this computer's own disks are held.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

static HELD: AtomicUsize = AtomicUsize::new(0);
static ENDING: AtomicBool = AtomicBool::new(false);

/// While this is alive the process is not ended by its exit timer.
#[must_use = "the section is held only while this is alive"]
#[derive(Debug)]
pub struct ExitHold(());

/// Takes a hold for a section that saves in more than one step. When the
/// process is already ending, the section is not started at all: this does
/// not return.
pub fn hold() -> ExitHold {
    loop {
        HELD.fetch_add(1, Ordering::SeqCst);
        if !ENDING.load(Ordering::SeqCst) {
            return ExitHold(());
        }
        HELD.fetch_sub(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Drop for ExitHold {
    fn drop(&mut self) {
        HELD.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether any section is held right now.
pub fn held() -> bool {
    HELD.load(Ordering::SeqCst) > 0
}

/// For the exit timer, when its time has come: whether the process may be
/// ended now. `true` only with no hold out, and from then on no new section
/// starts; the caller ends the process at once. Takes no lock.
pub fn end_now_unless_held() -> bool {
    ENDING.store(true, Ordering::SeqCst);
    if HELD.load(Ordering::SeqCst) == 0 {
        return true;
    }
    ENDING.store(false, Ordering::SeqCst);
    false
}

static PROGRESS: AtomicU64 = AtomicU64::new(0);

/// A library scan got one step further: one name listed, one game looked
/// at, one row written. A closing EmuWiz waits for a scan that keeps
/// stepping and ends one that has stopped (storage that does not answer).
/// A single long read of one large file takes no step while it lasts.
#[inline]
pub fn progress() {
    PROGRESS.fetch_add(1, Ordering::Relaxed);
}

/// How many steps scans have taken since the process started.
pub fn progress_count() -> u64 {
    PROGRESS.load(Ordering::Relaxed)
}

/// What a library file looked like when a transaction on it began.
type Stamp = (u64, u64, u64, i64, i64, i64, i64);

fn stamp(database: &Path) -> Option<Stamp> {
    let facts = std::fs::metadata(database).ok()?;
    Some((
        facts.dev(),
        facts.ino(),
        facts.size(),
        facts.mtime(),
        facts.mtime_nsec(),
        facts.ctime(),
        facts.ctime_nsec(),
    ))
}

static WRITES: Mutex<Vec<(u64, PathBuf, Option<Stamp>)>> = Mutex::new(Vec::new());
static NEXT_WRITE: AtomicU64 = AtomicU64::new(0);

/// A transaction that may wait for game storage while it is open (a scan).
/// Alive from just after the transaction begins until it has committed or
/// rolled back.
#[must_use = "the transaction is watched only while this is alive"]
#[derive(Debug)]
pub struct UnfinishedWrite(u64);

/// Call just after the transaction has begun (the write lock is then held,
/// so nobody else changes the file): remembers what the library file looks
/// like before this transaction has written any page into it.
pub fn unfinished_write(database: &Path) -> UnfinishedWrite {
    let id = NEXT_WRITE.fetch_add(1, Ordering::Relaxed);
    WRITES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((id, database.to_path_buf(), stamp(database)));
    UnfinishedWrite(id)
}

impl Drop for UnfinishedWrite {
    fn drop(&mut self) {
        WRITES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(id, _, _)| *id != self.0);
    }
}

/// For the exit timer: whether ending the process now could leave a library
/// that cannot be opened. True when an open transaction has already written
/// into its library file (the file no longer looks as it did when the
/// transaction began), and whenever that cannot be told: the file could not
/// be looked at then or now, or the list is in use this instant. Looks only
/// at the library file on this computer, never at game storage, and never
/// waits for a lock.
pub fn could_leave_library_inaccessible() -> bool {
    let writes = match WRITES.try_lock() {
        Ok(writes) => writes,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return true,
    };
    writes
        .iter()
        .any(|(_, database, before)| before.is_none() || stamp(database) != *before)
}
