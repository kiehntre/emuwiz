//! Closing EmuWiz while storage is not answering.
//!
//! The window goes away within seconds, whatever a background worker is
//! waiting for, and nothing a worker is writing is cut short:
//!
//! - Closing the window, or SIGTERM / SIGINT / SIGHUP, takes the same path:
//!   the signal only asks the window to close.
//! - The seal store's writer connection is closed first. Then the workers
//!   that write the library database (the catalogue load and scan, a source
//!   action) are waited for, briefly. One that has not finished is not
//!   waited for with the window open: it is kept, the window closes, and
//!   the process waits a few seconds more for it before it ends
//!   ([`finish_before_exit`]). A worker still waiting for storage then is
//!   left: its transaction was never committed, so SQLite rolls it back
//!   whole at the next open. Nothing unfinished is recorded as finished.
//! - Only when the window itself does not close (the interface thread is
//!   held) does the process end by itself after a few more seconds. A
//!   transaction still open then is rolled back by SQLite when the database
//!   is next opened, as after a power cut.

use eframe::egui;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a database worker is waited for while the window is still open.
pub(crate) const WINDOW_WAIT: Duration = Duration::from_secs(2);
/// How long after a stop signal the window may take to close before the
/// process ends by itself.
const FORCE_AFTER: Duration = Duration::from_secs(5);
const SEAL_WAIT: Duration = Duration::from_secs(2);
/// How long, after the window has closed, the process waits for a database
/// worker before it ends without it. Storage that does not answer may never
/// answer: an EmuWiz nobody can see must not stay behind holding the
/// library's write lock.
const EXIT_WAIT: Duration = Duration::from_secs(8);
const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// The signal that asked EmuWiz to close (0: none). Set only by the
/// handler, which does nothing else.
static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);
static WINDOW_CLOSING: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
/// Database workers still at work when the window closed.
static UNFINISHED: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

extern "C" fn on_stop_signal(signal: libc::c_int) {
    let _ = STOP_SIGNAL.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
}

/// Stop signals no longer end EmuWiz on the spot (which left its databases
/// to be released by the kernel whenever the last thread went): they ask
/// the window to close. Call once, before the window is made.
pub(crate) fn install() {
    for signal in STOP_SIGNALS {
        // SAFETY: a zeroed sigaction with a handler that only stores to an
        // atomic is valid; sigaction has no other effect on this process.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_stop_signal as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// Watches for a stop signal and closes `context`'s window when one comes.
pub(crate) fn attach(context: &egui::Context) {
    if WATCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let context = context.clone();
    let _ = std::thread::Builder::new()
        .name("stop-signal".into())
        .spawn(move || {
            while STOP_SIGNAL.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(100));
            }
            context.send_viewport_cmd(egui::ViewportCommand::Close);
            context.request_repaint();
            let until = Instant::now() + FORCE_AFTER;
            while Instant::now() < until {
                if WINDOW_CLOSING.load(Ordering::SeqCst) {
                    // The ordinary close is under way and ends the process.
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // The interface thread did not get to closing the window.
            close_databases();
            // SAFETY: ends the process without running anything further.
            unsafe { libc::_exit(128 + STOP_SIGNAL.load(Ordering::SeqCst)) };
        });
}

/// The window is closing: databases are closed before anything is waited
/// for. Call from the application's exit hook.
pub(crate) fn window_closing() {
    WINDOW_CLOSING.store(true, Ordering::SeqCst);
    close_databases();
}

/// Closes the connections this process keeps open between operations. A
/// writer in the middle of its work is waited for briefly and never cut
/// short.
pub(crate) fn close_databases() -> bool {
    archivefs_core::dat::rename_apply::seal::close_writer(SEAL_WAIT)
}

/// Waits up to `within` for a worker that writes a database. When it has
/// not finished it is kept for [`finish_before_exit`] instead of being
/// waited for with the window open. Returns whether it finished.
pub(crate) fn join_within(worker: JoinHandle<()>, within: Duration) -> bool {
    let until = Instant::now() + within;
    while !worker.is_finished() {
        if Instant::now() >= until {
            UNFINISHED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(worker);
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = worker.join();
    true
}

/// After the window has closed, before the process ends: waits, for a few
/// seconds in all, for the database workers that were still at work, then
/// closes the databases again (a worker may have opened one). Returns how
/// many workers were waited for.
pub fn finish_before_exit() -> usize {
    let unfinished = std::mem::take(
        &mut *UNFINISHED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let waited = unfinished.len();
    let until = Instant::now() + EXIT_WAIT;
    for worker in unfinished {
        while !worker.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        if worker.is_finished() {
            let _ = worker.join();
        } else {
            // Still waiting for storage that does not answer. The process
            // ends without it: its open transaction was never committed, so
            // SQLite rolls it back whole when the database is next opened,
            // and the scan it belonged to is not recorded at all.
            eprintln!(
                "emuwiz: closing while a library update was still waiting for storage; \
                 the update was not saved and can be run again"
            );
        }
    }
    close_databases();
    waited
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_worker_is_joined_and_a_busy_one_is_kept_not_abandoned() {
        let quick = std::thread::spawn(|| {});
        assert!(join_within(quick, Duration::from_secs(5)));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let wrote = std::sync::Arc::clone(&done);
        // A worker in the middle of its transaction when the window closes.
        let busy = std::thread::spawn(move || {
            let _ = gate.recv_timeout(Duration::from_secs(20));
            wrote.store(true, Ordering::SeqCst);
        });
        let asked = Instant::now();
        assert!(!join_within(busy, Duration::from_millis(100)));
        // The window is not held for it...
        assert!(asked.elapsed() < Duration::from_secs(2));
        assert!(!done.load(Ordering::SeqCst));
        // ...and the process does not end before it has finished.
        release.send(()).unwrap();
        assert!(finish_before_exit() >= 1);
        assert!(done.load(Ordering::SeqCst));
    }
}
