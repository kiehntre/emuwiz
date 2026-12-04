//! The finder's own RetroArch child: started here, driven over its stdin and
//! stdout, and stopped here. Shared launch code (`launch::process_spawn`,
//! the #534 Force close path) is neither used nor changed: its spawn paths
//! all disconnect stdin and stdout, which this session needs.
//!
//! **Local stop, for independent review.** [`FinderChild::stop`] sends
//! `QUIT` over stdin and waits; if the child is still running it sends ONE
//! `SIGTERM` to this child and waits again. Nothing else, ever: no SIGKILL,
//! no second signal, no signal to a process group, no PID lookup. The signal goes to
//! `Child::id()` only while the child is unreaped (`try_wait` has just
//! returned `None` and only this struct can reap it), so the number cannot
//! have been reused by another process. Automatic stopping is acceptable
//! here because a finder session only ever uses scratch saves and states;
//! a forced close is logged and reported with [`FORCE_CLOSED_NOTICE`].
//!
//! **"Never SIGKILL" holds only when `program` is RetroArch itself.** If it
//! is a sandbox launcher (bwrap with `--die-with-parent` or a PID
//! namespace), the one SIGTERM goes to the launcher, and the kernel then
//! ends RetroArch with SIGKILL when the launcher exits. The finder itself
//! still sends exactly one SIGTERM and nothing else.
//!
//! **Unsafe code, for the reviewer:**
//! - `libc::kill(pid, SIGTERM)` in [`FinderChild::stop`] (see its comment).
//!   Follow-up: pidfd ownership, as the shared launch spawn uses.
//! - A `pre_exec` hook that marks descriptors 3 and up close-on-exec with
//!   `close_range(CLOSE_RANGE_CLOEXEC)`, the same step as the shared launch
//!   spawn (`launch::process_spawn`, not changed). Standard I/O is already
//!   in place when it runs, so only inherited extras are closed.
//!
//! **Own process group (W0, F-finder-interrupt).** Each child is started in
//! a new process group of its own (`process_group(0)`), so a terminal's
//! Ctrl+C, Ctrl+\\ or hang-up reaches only the finder, which then runs the
//! stop above. Before, the kernel also signalled RetroArch and dbus-daemon
//! directly: a repeated Ctrl+C could end RetroArch with `exit(1)` or
//! `abort()` (reported as a crash), and Ctrl+\\ dumped core. No signal is
//! ever sent to the group; it only keeps terminal signals away (owner
//! approval 2026-11-26, scoped W0 lifecycle correction).
//!
//! **Parent death (owner 2026-11-26).** Its own process group means a dead
//! finder no longer takes RetroArch with it through the terminal. So each
//! child asks the kernel, before exec, for ONE `SIGTERM` when its parent
//! dies (`PR_SET_PDEATHSIG`), then checks the parent is still the finder
//! (closing the race of a parent that died before the request). Linux sends
//! it when the parent *thread* that started the child ends; every finder
//! child is started on the thread that owns the session for its whole life
//! (the CLI's main thread; the GUI lane's one worker thread per session,
//! which always runs the close step before it ends), so it fires when the
//! finder is gone without closing, and in one more case: when the GUI lane's
//! close step reports a child still running (it ignored `QUIT` and the one
//! `SIGTERM`) and the worker thread then ends while the GUI lives on; that
//! child then gets the kernel's `SIGTERM` as a second one. It is always the
//! kernel's signal, sent only to this child: still never SIGKILL, never a
//! group, never a PID lookup. A child that exits on it is then a leftover the
//! sweep can find. The hook first restores the default `SIGTERM` action: the
//! CLI catches `SIGTERM`, and a child that inherited that handler until exec
//! would absorb a death signal arriving in that window. The kernel clears the
//! request when it execs a set-uid or file-capability program, so a launcher
//! of that kind would lose this protection.
//!
//! Timeouts: [`QUIT_WAIT`] and [`TERM_WAIT`]. RetroArch ignores a single
//! stdin `QUIT` while `quit_press_twice` is on (its default); the session
//! config turns that off and the session also sends a second `QUIT`.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::registrations::ErrorLog;

// The three stop notices (owner wording, 2026-11-23).
/// Shown when the finder's RetroArch closed by itself or on `QUIT`.
pub const CLOSED_NOTICE: &str =
    "Finder session closed. Scratch data discarded; your real saves were not touched.";
/// Shown whenever the finder had to force its session closed.
pub const FORCE_CLOSED_NOTICE: &str = "The finder had to be force-closed. Scratch data was discarded. Your real saves were not touched.";
/// Shown when RetroArch exited by itself, or after `QUIT`, with a non-zero
/// exit code or because of a signal that is not a crash.
pub const STOPPED_UNEXPECTEDLY_NOTICE: &str = "The finder stopped unexpectedly. Scratch data was discarded. Your real saves were not touched.";
/// Shown when RetroArch ended on a crash signal (see [`CRASH_SIGNALS`]):
/// it crashed by itself; the finder did not stop it.
pub const CRASHED_NOTICE: &str = "RetroArch crashed by itself; the finder did not close it. Scratch data was discarded. Your real saves were not touched.";
/// Shown when RetroArch is still running after `QUIT` and the one SIGTERM,
/// or when the stop could not be carried out.
pub const NOT_CLOSED_NOTICE: &str =
    "The finder is still running. Please close its window yourself.";

/// How long to wait for RetroArch to exit after `QUIT`.
pub const QUIT_WAIT: Duration = Duration::from_secs(4);
/// How long to wait after the one SIGTERM.
pub const TERM_WAIT: Duration = Duration::from_secs(3);

/// Bound on the standard error kept for diagnostics.
const STDERR_LIMIT: usize = 64 * 1024;

/// How the session's RetroArch ended.
#[derive(Debug)]
pub enum StopOutcome {
    /// It had already exited before the stop began.
    AlreadyExited(ExitStatus),
    /// It exited after `QUIT`.
    ClosedOnQuit(ExitStatus),
    /// It ignored `QUIT` and exited after the one SIGTERM.
    ForceClosed(ExitStatus),
    /// It ended on a crash signal ([`CRASH_SIGNALS`]), at any point of the
    /// stop. `after_sigterm`: the finder had already sent its one SIGTERM
    /// (a crash signal is still the process's own fault, never the
    /// finder's request, which is SIGTERM only).
    Crashed {
        status: ExitStatus,
        after_sigterm: bool,
    },
    /// Still running after `QUIT` and the one SIGTERM. Nothing more is sent.
    StillRunning { pid: u32 },
    /// The stop could not be carried out (for example, waiting failed).
    Failed(String),
}

impl StopOutcome {
    /// The sentence for the user. Every outcome has one.
    pub fn notice(&self) -> &'static str {
        match self {
            // Clean only with exit code 0; any other code or a signal is not.
            Self::AlreadyExited(s) | Self::ClosedOnQuit(s) if s.success() => CLOSED_NOTICE,
            Self::AlreadyExited(_) | Self::ClosedOnQuit(_) => STOPPED_UNEXPECTEDLY_NOTICE,
            Self::ForceClosed(_) => FORCE_CLOSED_NOTICE,
            Self::Crashed { .. } => CRASHED_NOTICE,
            Self::StillRunning { .. } | Self::Failed(_) => NOT_CLOSED_NOTICE,
        }
    }

    /// True once the process has certainly ended (any exit status).
    pub fn exited(&self) -> bool {
        matches!(
            self,
            Self::AlreadyExited(_)
                | Self::ClosedOnQuit(_)
                | Self::ForceClosed(_)
                | Self::Crashed { .. }
        )
    }

    /// A plain description for people and logs (never the Rust form).
    pub fn describe(&self) -> String {
        fn status_text(s: &ExitStatus) -> String {
            match (s.code(), s.signal()) {
                (Some(code), _) => format!("exit code {code}"),
                (None, Some(sig)) => format!("signal {sig} ({})", signal_name(sig)),
                _ => "unknown exit status".into(),
            }
        }
        match self {
            Self::AlreadyExited(s) => format!("RetroArch had already ended ({})", status_text(s)),
            Self::ClosedOnQuit(s) => format!("RetroArch closed when asked ({})", status_text(s)),
            Self::ForceClosed(s) => format!(
                "RetroArch ignored the request to close and was stopped with one SIGTERM ({})",
                status_text(s)
            ),
            Self::Crashed {
                status,
                after_sigterm,
            } => format!(
                "RetroArch crashed by itself with {}{}",
                status_text(status),
                if *after_sigterm {
                    "; the finder had sent one SIGTERM, but a crash signal is not caused by it"
                } else {
                    "; the finder had not asked it to stop"
                }
            ),
            Self::StillRunning { pid } => {
                format!("RetroArch (process {pid}) is still running; nothing more was sent")
            }
            Self::Failed(m) => format!("the finder could not stop RetroArch: {m}"),
        }
    }

    /// Re-labels an ended process whose status is a crash signal.
    fn classified(self, after_sigterm: bool) -> Self {
        match self {
            Self::AlreadyExited(status)
            | Self::ClosedOnQuit(status)
            | Self::ForceClosed(status)
                if is_crash(&status) =>
            {
                Self::Crashed {
                    status,
                    after_sigterm,
                }
            }
            other => other,
        }
    }
}

/// Signals that mean the process faulted or aborted by itself. The finder
/// only ever sends SIGTERM, so none of these is its request.
pub const CRASH_SIGNALS: [libc::c_int; 7] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGABRT,
    libc::SIGTRAP,
    libc::SIGSYS,
];

fn is_crash(status: &ExitStatus) -> bool {
    status.signal().is_some_and(|s| CRASH_SIGNALS.contains(&s))
}

fn signal_name(sig: libc::c_int) -> &'static str {
    match sig {
        libc::SIGSEGV => "segmentation fault",
        libc::SIGBUS => "bus error",
        libc::SIGILL => "illegal instruction",
        libc::SIGFPE => "arithmetic fault",
        libc::SIGABRT => "aborted",
        libc::SIGTRAP => "trap",
        libc::SIGSYS => "bad system call",
        libc::SIGTERM => "terminated",
        libc::SIGKILL => "killed",
        _ => "other signal",
    }
}

/// Environment variable names that are never passed to the child.
fn is_proxy_variable(name: &OsStr) -> bool {
    name.to_str()
        .map(|n| n.to_ascii_lowercase().ends_with("_proxy"))
        .unwrap_or(true)
}

/// A start that failed. `stop` says how the child was stopped when it had
/// already been started (a failure after the process existed); `None` means
/// no process was started.
#[derive(Debug)]
pub struct SpawnError {
    pub error: std::io::Error,
    pub stop: Option<StopOutcome>,
}

impl SpawnError {
    fn not_started(error: std::io::Error) -> Self {
        Self { error, stop: None }
    }

    /// True when the child was started and is not confirmed stopped (same
    /// rule as the finder's `stopped`): whatever it may use must be kept.
    pub fn may_still_run(&self) -> bool {
        self.stop.as_ref().is_some_and(|stop| !stop.exited())
    }
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.stop {
            None => write!(f, "{}", self.error),
            Some(stop) => write!(f, "{} ({})", self.error, stop.describe()),
        }
    }
}

// Test-only seam: when set on the calling thread, starting the reader for
// the child's standard error fails as if the system could not create a
// thread. Thread-local, so tests running in parallel never see it.
#[cfg(test)]
thread_local! {
    pub(super) static FAIL_STDERR_READER: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Starts the live reader for the child's standard error ([`ErrorLog`]; what
/// it keeps for diagnostics is bounded). Never panics: a thread that cannot
/// be created, or a pipe that cannot be read live, is returned as an error.
fn start_stderr_reader(
    stderr: std::process::ChildStderr,
) -> std::io::Result<(ErrorLog, thread::JoinHandle<Vec<u8>>)> {
    #[cfg(test)]
    if FAIL_STDERR_READER.with(std::cell::Cell::get) {
        return Err(std::io::Error::other("test: no thread could be created"));
    }
    let log = ErrorLog::new(stderr.into(), STDERR_LIMIT)?;
    let reader = log.clone();
    let thread = thread::Builder::new()
        .name("cheat-finder-stderr".into())
        .spawn(move || reader.drain_to_end())?;
    Ok((log, thread))
}

pub struct FinderChild {
    child: Child,
    sigterm_sent: bool,
    stopped: bool,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
    log: Option<ErrorLog>,
}

impl FinderChild {
    /// Starts `program` (an absolute path) with `args`, an EMPTY environment
    /// plus `environment` minus any `*_proxy` variable, piped stdin and
    /// stdout, and standard error drained (bounded) on a thread. Inherited
    /// descriptors from 3 up are closed at exec. Callers pass the session's
    /// five-name environment ([`super::FinderEnvironment`]).
    pub(super) fn spawn(
        program: &Path,
        args: &[OsString],
        environment: &[(OsString, OsString)],
    ) -> Result<(Self, ChildStdin, ChildStdout), SpawnError> {
        if !program.is_absolute() {
            return Err(SpawnError::not_started(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the finder's program path must be absolute",
            )));
        }
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(
                environment
                    .iter()
                    .filter(|(k, _)| !is_proxy_variable(k))
                    .cloned(),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            // Own process group: terminal signals reach only the finder.
            command.process_group(0);
            // The finder's pid, read before fork: after the death request
            // the child's parent must still be it (else it already died).
            // SAFETY: getpid has no preconditions.
            let finder = unsafe { libc::getpid() };
            // SAFETY: signal, prctl(PR_SET_PDEATHSIG) and getppid are single
            // async-signal-safe syscalls, run in the child after fork and
            // before exec; they touch no memory of ours.
            unsafe {
                command.pre_exec(move || {
                    // The CLI's caught SIGTERM would otherwise stay in force
                    // until exec and absorb a death signal.
                    if libc::signal(libc::SIGTERM, libc::SIG_DFL) == libc::SIG_ERR {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGTERM as libc::c_ulong,
                        0,
                        0,
                        0,
                    ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::getppid() != finder {
                        // No allocation after fork: an error number only.
                        return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                    }
                    Ok(())
                });
            }
            // SAFETY: close_range is one async-signal-safe syscall, run in
            // the child after fork and after standard I/O is set up. It only
            // marks descriptors 3.. close-on-exec. Mirrors the shared launch
            // spawn (launch::process_spawn), which is not changed.
            unsafe {
                command.pre_exec(|| {
                    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
                    if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, CLOSE_RANGE_CLOEXEC)
                        != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let child = command.spawn().map_err(SpawnError::not_started)?;
        // The process exists from here: it is wrapped at once, so every
        // failure below stops it (and a panic stops it through Drop).
        let mut finder = Self {
            child,
            sigterm_sent: false,
            stopped: false,
            stderr: None,
            log: None,
        };
        let (Some(stdin), Some(stdout), Some(stderr)) = (
            finder.child.stdin.take(),
            finder.child.stdout.take(),
            finder.child.stderr.take(),
        ) else {
            // Cannot happen with piped stdio; never leave it running undriven.
            return Err(finder.stop_after_failed_spawn(std::io::Error::other(
                "the child's pipes were not created",
            )));
        };
        match start_stderr_reader(stderr) {
            Ok((log, reader)) => {
                finder.log = Some(log);
                finder.stderr = Some(reader);
            }
            Err(e) => {
                drop((stdin, stdout));
                return Err(
                    finder.stop_after_failed_spawn(std::io::Error::other(format!(
                        "could not start the reader for its error output: {e}"
                    ))),
                );
            }
        }
        Ok((finder, stdin, stdout))
    }

    /// The child was started but its start could not be finished: stop it
    /// (no QUIT channel exists yet, so the one SIGTERM) and say how.
    fn stop_after_failed_spawn(mut self, error: std::io::Error) -> SpawnError {
        let stop = self.stop(None, Duration::ZERO, Duration::from_secs(5));
        log::warn!("cheat finder: a started child was stopped after its start failed: {stop:?}");
        SpawnError {
            error,
            stop: Some(stop),
        }
    }

    /// True once the child has exited by itself (or cannot be observed, so
    /// that the caller closes it the normal way and reports what happened).
    /// Only reads its exit status; nothing is sent to it.
    pub fn has_exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// Diagnostic only.
    /// The child's log, read live.
    pub(super) fn log(&self) -> Option<ErrorLog> {
        self.log.clone()
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// `QUIT` (if `stdin` is given), wait up to `quit_wait`; then, if still
    /// running, ONE SIGTERM to this child and wait up to `term_wait`.
    ///
    /// An end on a crash signal is reported as [`StopOutcome::Crashed`]
    /// whichever step saw it.
    pub fn stop(
        &mut self,
        stdin: Option<&mut ChildStdin>,
        quit_wait: Duration,
        term_wait: Duration,
    ) -> StopOutcome {
        let outcome = self.stop_steps(stdin, quit_wait, term_wait);
        outcome.classified(self.sigterm_sent)
    }

    fn stop_steps(
        &mut self,
        stdin: Option<&mut ChildStdin>,
        quit_wait: Duration,
        term_wait: Duration,
    ) -> StopOutcome {
        self.stopped = true;
        match self.child.try_wait() {
            Ok(Some(status)) => return StopOutcome::AlreadyExited(status),
            Ok(None) => {}
            Err(e) => return StopOutcome::Failed(format!("cannot observe the child: {e}")),
        }
        if let Some(stdin) = stdin {
            let _ = stdin.write_all(b"QUIT\n").and_then(|()| stdin.flush());
        }
        match self.wait_up_to(quit_wait) {
            Ok(Some(status)) => return StopOutcome::ClosedOnQuit(status),
            Ok(None) => {}
            Err(e) => return StopOutcome::Failed(e),
        }
        if !self.sigterm_sent {
            // Re-check immediately before signalling: `None` here means the
            // child is not reaped, so its number still names this child.
            match self.child.try_wait() {
                Ok(Some(status)) => return StopOutcome::ClosedOnQuit(status),
                Ok(None) => {}
                Err(e) => return StopOutcome::Failed(format!("cannot observe the child: {e}")),
            }
            let Ok(pid) = libc::pid_t::try_from(self.child.id()) else {
                return StopOutcome::Failed("child process number out of range".into());
            };
            if pid <= 0 {
                return StopOutcome::Failed(
                    "refusing to signal a non-positive process number".into(),
                );
            }
            log::warn!("cheat finder: child {pid} has not exited; sending it one SIGTERM");
            // SAFETY: plain kill(2) on a positive PID of our own unreaped
            // child (never 0 or negative, so never a group).
            let sent = unsafe { libc::kill(pid, libc::SIGTERM) };
            self.sigterm_sent = true;
            if sent != 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return StopOutcome::Failed(format!("SIGTERM failed: {error}"));
                }
            }
        }
        match self.wait_up_to(term_wait) {
            Ok(Some(status)) => StopOutcome::ForceClosed(status),
            Ok(None) => {
                log::warn!(
                    "cheat finder: child still running after one SIGTERM; nothing more is sent"
                );
                StopOutcome::StillRunning {
                    pid: self.child.id(),
                }
            }
            Err(e) => StopOutcome::Failed(e),
        }
    }

    /// What the child wrote to standard error (bounded), once it has exited.
    /// Call only after [`Self::stop`] reported an exit; otherwise it
    /// returns at once with nothing.
    pub fn take_stderr(&mut self) -> Vec<u8> {
        match (self.child.try_wait(), self.stderr.take()) {
            (Ok(Some(_)), Some(handle)) => handle.join().unwrap_or_default(),
            (_, handle) => {
                self.stderr = handle;
                Vec::new()
            }
        }
    }

    fn wait_up_to(&mut self, limit: Duration) -> Result<Option<ExitStatus>, String> {
        let deadline = Instant::now() + limit;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Ok(Some(status)),
                Ok(None) if Instant::now() >= deadline => return Ok(None),
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(format!("cannot observe the child: {e}")),
            }
        }
    }
}

impl Drop for FinderChild {
    /// A session that was never stopped is stopped the same way (no QUIT
    /// channel is left by now, so it is the one SIGTERM).
    fn drop(&mut self) {
        if !self.stopped {
            let outcome = self.stop(None, Duration::ZERO, Duration::from_secs(5));
            log::info!("cheat finder: session dropped without stop: {outcome:?}");
        }
    }
}
