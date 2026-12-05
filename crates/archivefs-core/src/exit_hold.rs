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
//! A held section must never wait for game storage: it would bring back the
//! EmuWiz that never ends. Only configuration and library database writes
//! on this computer's own disks are held.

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
