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
/// The exit timer's allowance over the waits it backs up.
const EXIT_MARGIN: Duration = Duration::from_secs(2);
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
            // Whatever happens next, the process ends: nothing the timer
            // does can wait for anything.
            end_process_after(FORCE_AFTER + SEAL_WAIT + EXIT_WAIT + EXIT_MARGIN);
            let until = Instant::now() + FORCE_AFTER;
            while Instant::now() < until {
                if WINDOW_CLOSING.load(Ordering::SeqCst) {
                    // The ordinary close is under way; it sets its own bound.
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // The interface thread did not get to closing the window. The
            // seal writer is closed (it waits a bounded time, and the timer
            // above does not wait for it), then the process ends.
            close_databases();
            end_process_after(Duration::ZERO);
        });
}

/// Milliseconds after [`started`] at which the process ends by itself
/// (`u64::MAX`: never).
static ENDS_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
static TIMER: AtomicBool = AtomicBool::new(false);

fn started() -> Instant {
    static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *STARTED.get_or_init(Instant::now)
}

/// The process ends no later than `after` from now, whatever any other
/// thread is waiting for: a dedicated thread that only sleeps, reads an
/// atomic and calls `_exit`. It takes no lock and touches no database, so
/// a worker stuck on storage while holding the library's write lock cannot
/// hold it. An earlier bound already set is kept.
///
/// What ending this way leaves: a transaction still open was never
/// committed, so SQLite rolls it back whole when the database is next
/// opened (as after a power cut), and with it the record of the operation
/// it belonged to. Nothing unfinished is recorded as finished.
pub(crate) fn end_process_after(after: Duration) {
    let at = (started().elapsed() + after).as_millis() as u64;
    ENDS_AT.fetch_min(at, Ordering::SeqCst);
    if TIMER.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("exit-timer".into())
        .spawn(|| {
            loop {
                if started().elapsed().as_millis() as u64 >= ENDS_AT.load(Ordering::SeqCst) {
                    let signal = STOP_SIGNAL.load(Ordering::SeqCst);
                    let code = if signal == 0 { 0 } else { 128 + signal };
                    // SAFETY: ends the process without running anything further.
                    unsafe { libc::_exit(code) };
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
}

/// The window is closing: databases are closed before anything is waited
/// for. Call from the application's exit hook.
pub(crate) fn window_closing() {
    WINDOW_CLOSING.store(true, Ordering::SeqCst);
    close_databases();
    // Armed only now, with the seal writer closed: from here the process
    // ends within the bound, whether or not a worker ever comes back.
    end_process_after(WINDOW_WAIT + EXIT_WAIT + EXIT_MARGIN);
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
    finish_within(EXIT_WAIT)
}

fn finish_within(wait: Duration) -> usize {
    let unfinished = std::mem::take(
        &mut *UNFINISHED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let waited = unfinished.len();
    let until = Instant::now() + wait;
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

    const STUCK_CHILD: &str = "EMUWIZ_TEST_STUCK_SCAN_DB";

    /// The child of the test below: an EmuWiz whose scan holds the
    /// library's write lock, in an open transaction, and never comes back.
    #[test]
    fn stuck_scan_child() {
        let Some(database) = std::env::var_os(STUCK_CHILD) else {
            return;
        };
        let (holding, held) = std::sync::mpsc::channel::<()>();
        let scan = std::thread::spawn(move || {
            let mut connection = rusqlite::Connection::open(database).unwrap();
            let transaction = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            transaction
                .execute("INSERT INTO scan_runs (status) VALUES ('running')", [])
                .unwrap();
            transaction
                .execute("INSERT INTO games (name) VALUES ('half')", [])
                .unwrap();
            holding.send(()).unwrap();
            // Storage that never answers.
            loop {
                std::thread::park();
            }
        });
        held.recv().unwrap();
        // The window closes; the process is then to end by itself.
        assert!(!join_within(scan, Duration::from_millis(100)));
        WINDOW_CLOSING.store(true, Ordering::SeqCst);
        close_databases();
        end_process_after(Duration::from_millis(600));
        // What the launchers did before the bound existed: wait for the
        // worker for as long as it takes.
        loop {
            std::thread::park();
        }
    }

    /// Regression: closing EmuWiz while a scan was waiting for storage
    /// left the process behind for as long as the storage stayed silent,
    /// holding the library's write lock. It now ends within its bound, and
    /// what the scan had written is rolled back whole: no half-written
    /// rows, and no scan recorded, least of all as complete.
    #[test]
    fn closing_with_a_scan_stuck_in_its_transaction_ends_the_process_and_rolls_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("library.sqlite3");
        {
            let connection = rusqlite::Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE scan_runs (id INTEGER PRIMARY KEY, status TEXT NOT NULL);
                     CREATE TABLE games (name TEXT NOT NULL);
                     INSERT INTO scan_runs (status) VALUES ('complete');
                     INSERT INTO games (name) VALUES ('before');",
                )
                .unwrap();
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "shutdown::tests::stuck_scan_child",
                "--nocapture",
            ])
            .env(STUCK_CHILD, &database)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let asked = Instant::now();
        let ended = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if asked.elapsed() > Duration::from_secs(20) {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if ended.is_none() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the process was still there 20 s after its window closed");
        }
        // A new EmuWiz opens the library and writes to it at once.
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection.busy_timeout(Duration::from_millis(250)).unwrap();
        let rows = |sql: &str| -> Vec<String> {
            let mut statement = connection.prepare(sql).unwrap();
            statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(rows("SELECT name FROM games"), ["before"]);
        assert_eq!(rows("SELECT status FROM scan_runs"), ["complete"]);
        connection
            .execute("INSERT INTO games (name) VALUES ('after')", [])
            .unwrap();
    }
}
