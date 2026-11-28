//! The finder's own worker lane, for the GUI (Tier A: it owns the life of
//! the finder's RetroArch child while a page uses it).
//!
//! One thread per session owns the running finder. The caller never blocks
//! on it: it sends one request at a time and reads events.
//!
//! - **Stale results never get through.** Every event names its session;
//!   an answer is accepted only for the one request the lane is waiting
//!   for, and only when its round is the round that request can give (a
//!   start gives round 0, an answer the next round, undo the round before,
//!   list the same round). Anything else is dropped and counted.
//! - **Closing is always the finder's normal quit path**
//!   ([`FinderRun::close`]: `QUIT`, then at most one SIGTERM to its own
//!   child, then the scratch folder is discarded, or kept and reported if
//!   the child cannot be confirmed stopped). It runs when the caller asks,
//!   when the caller drops the lane, when the child exits by itself (the
//!   person closed the game window), and after an unexpected failure.
//! - The lane itself never signals a process and never deletes a folder.
//! - [`leftovers`] only lists what earlier sessions left behind.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::finder::{FinderArgs, FinderRun, Reply, StartFailure};
use super::retroarch_stdin::FinderLaunch;
use super::retroarch_stdin::backend::DEFAULT_REPLY_TIMEOUT;
use super::retroarch_stdin::bus::{BUS_TERM_WAIT, RUNTIME_PREFIX};
use super::scratch_cleanup::{MARKER, SESSION_PREFIX};
use super::script::Command;

/// How often an idle lane checks whether its child has exited by itself.
/// Only the child's exit status is looked at; nothing is sent to it.
pub const IDLE_CHECK: Duration = Duration::from_millis(500);

/// How long a close may take when RetroArch hangs: W2's put-back of
/// changed values (its pause: one reply wait, since a hang breaks the link
/// and every later write is then refused without waiting), the two status round trips
/// between the two `QUIT`s, the finder's `QUIT` wait, its one SIGTERM wait,
/// the private bus's one SIGTERM wait, and a margin for the scratch folder
/// (2 + 4 + 4 + 3 + 3 + 1 = 17 s; the reply wait is 2 s).
pub fn close_wait() -> Duration {
    3 * DEFAULT_REPLY_TIMEOUT
        + FinderLaunch::DEFAULT_QUIT_WAIT
        + FinderLaunch::DEFAULT_TERM_WAIT
        + BUS_TERM_WAIT
        + Duration::from_secs(1)
}

/// What a lane runs. [`FinderRun`] in use; a fake in tests.
pub trait LaneSession {
    /// The reply describing the session when it started.
    fn started(&self) -> Reply;
    /// Folders this session owns while it runs (its scratch folder and its
    /// bus folder), so they are never reported as left over.
    fn owned_paths(&self) -> Vec<PathBuf>;
    fn run(&mut self, cmd: &Command) -> Result<Reply, String>;
    /// True once the child has exited by itself. Must send nothing.
    fn child_exited(&mut self) -> bool;
    /// The normal quit path.
    fn close(self) -> Reply;
    /// W3: how long until a freeze tick is due (`None`: nothing held).
    fn tick_due(&self) -> Option<Duration> {
        None
    }
    /// W3: one freeze tick if due; a reply only when holding stopped.
    fn tick(&mut self) -> Option<Reply> {
        None
    }
}

impl LaneSession for FinderRun {
    fn started(&self) -> Reply {
        self.started.clone()
    }
    fn owned_paths(&self) -> Vec<PathBuf> {
        FinderRun::owned_paths(self)
    }
    fn run(&mut self, cmd: &Command) -> Result<Reply, String> {
        FinderRun::run(self, cmd)
    }
    fn child_exited(&mut self) -> bool {
        FinderRun::child_exited(self)
    }
    fn close(self) -> Reply {
        FinderRun::close(self)
    }
    fn tick_due(&self) -> Option<Duration> {
        FinderRun::tick_due(self)
    }
    fn tick(&mut self) -> Option<Reply> {
        FinderRun::tick(self)
    }
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// The caller asked (Stop, leaving the page, closing the app).
    Asked,
    /// The child exited by itself, for example the game window was closed.
    ChildExited,
    /// The caller dropped the lane without asking.
    CallerGone,
    /// Something in the finder failed unexpectedly.
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LaneEvent {
    Started {
        session: u64,
        reply: Reply,
        owned: Vec<PathBuf>,
    },
    StartFailed {
        session: u64,
        failure: StartFailure,
    },
    Answer {
        session: u64,
        request: u64,
        result: Result<Reply, String>,
    },
    /// W3: holding values stopped by itself between commands (a freeze tick
    /// failed or was refused); every held value was released.
    Notice {
        session: u64,
        reply: Reply,
    },
    /// The session was closed through the normal quit path; `closing` says
    /// what happened to RetroArch and to the scratch folder.
    Ended {
        session: u64,
        why: EndReason,
        closing: Reply,
    },
}

impl LaneEvent {
    pub fn session(&self) -> u64 {
        match self {
            Self::Started { session, .. }
            | Self::StartFailed { session, .. }
            | Self::Answer { session, .. }
            | Self::Notice { session, .. }
            | Self::Ended { session, .. } => *session,
        }
    }
}

/// Why a request was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The session has not started yet.
    Starting,
    /// Another request is still being answered.
    Busy,
    /// The session has ended (or failed to start).
    Ended,
    /// `quit` is not a request: use [`FinderLane::close`].
    UseClose,
    /// Close was asked; the session's end follows. Nothing more is sent.
    Closing,
}

// One message at a time; a command keeps its (W5) file path inline so it
// stays `Copy`, which makes this variant large on purpose.
#[allow(clippy::large_enum_variant)]
enum Msg {
    Run { request: u64, cmd: Command },
    Close,
}

/// One finder session on its own thread.
pub struct FinderLane {
    session: u64,
    next_request: u64,
    waiting: Option<(u64, Command)>,
    last_round: Option<u64>,
    started: bool,
    ended: bool,
    to_worker: Option<Sender<Msg>>,
    events: Receiver<LaneEvent>,
    stale: u64,
}

/// The closing note of a start that panicked.
pub const STARTER_PANIC_NOTICE: &str = "The game may still be running; its temporary folder, if \
     one was made, is kept. Your real saves were not touched.";

impl FinderLane {
    /// Starts a finder session on a new thread. `session` is the caller's
    /// number for it (a new one for every start); `wake` is called after
    /// every event, for example to repaint a window.
    pub fn start(session: u64, args: FinderArgs, wake: impl Fn() + Send + 'static) -> Self {
        Self::start_with(session, move || FinderRun::start(args), wake)
    }

    /// [`Self::start`] with any [`LaneSession`].
    pub fn start_with<S, F>(session: u64, starter: F, wake: impl Fn() + Send + 'static) -> Self
    where
        S: LaneSession + 'static,
        F: FnOnce() -> Result<S, StartFailure> + Send + 'static,
    {
        let (to_worker, msgs) = mpsc::channel();
        let (events_tx, events) = mpsc::channel();
        let failed_tx = events_tx.clone();
        let spawned = thread::Builder::new()
            .name("cheat-finder-lane".into())
            .spawn(move || worker(session, starter, msgs, events_tx, wake));
        let mut lane = Self {
            session,
            next_request: 1,
            waiting: None,
            last_round: None,
            started: false,
            ended: false,
            to_worker: Some(to_worker),
            events,
            stale: 0,
        };
        if let Err(e) = spawned {
            log::warn!("cheat finder: could not start its worker thread: {e}");
            lane.not_spawned(&failed_tx);
        }
        lane
    }

    /// The worker thread could not be started, so the starter never ran:
    /// the lane reports that as a failed start (nothing started, nothing to
    /// close), and ends only when that report is read, like any other end.
    fn not_spawned(&mut self, events: &Sender<LaneEvent>) {
        self.to_worker = None;
        let _ = events.send(LaneEvent::StartFailed {
            session: self.session,
            failure: StartFailure {
                reason: "The finder could not start its worker; nothing was started.".into(),
                closing: None,
                diagnostics: None,
                kept_log: None,
            },
        });
    }

    pub fn session(&self) -> u64 {
        self.session
    }

    /// True while a request is being answered or the session is starting.
    pub fn busy(&self) -> bool {
        !self.ended && (!self.started || self.waiting.is_some())
    }

    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Answers dropped as stale so far.
    pub fn stale_dropped(&self) -> u64 {
        self.stale
    }

    /// Sends one request. Only one may be outstanding.
    pub fn send(&mut self, cmd: Command) -> Result<u64, Refused> {
        if self.ended {
            return Err(Refused::Ended);
        }
        if cmd == Command::Quit {
            return Err(Refused::UseClose);
        }
        let Some(to_worker) = self.to_worker.as_ref() else {
            // Close was asked. Only the end the lane's thread reports may
            // end the lane, so its close is never cut short.
            return Err(Refused::Closing);
        };
        if !self.started {
            return Err(Refused::Starting);
        }
        if self.waiting.is_some() {
            return Err(Refused::Busy);
        }
        let request = self.next_request;
        if to_worker.send(Msg::Run { request, cmd }).is_err() {
            // The thread is gone: `poll` reports how it ended (or that it
            // ended without a word); only that ends the lane.
            return Err(Refused::Ended);
        }
        self.next_request += 1;
        self.waiting = Some((request, cmd));
        Ok(request)
    }

    /// Asks for the normal quit path. Does not wait; the `Ended` event
    /// follows. Asking again does nothing.
    pub fn close(&mut self) {
        if let Some(tx) = self.to_worker.take() {
            let _ = tx.send(Msg::Close);
        }
    }

    /// The events that arrived, with stale ones removed. If the lane's
    /// thread is gone without having said how the session ended, the lane
    /// ends here as failed, so a page never stays busy.
    pub fn poll(&mut self) -> Vec<LaneEvent> {
        let mut out = Vec::new();
        loop {
            let event = match self.events.try_recv() {
                Ok(event) => event,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.ended {
                        break;
                    }
                    let text = "The finder stopped unexpectedly. Its scratch folder may still \
                                be there and will be reported as left over."
                        .to_string();
                    LaneEvent::Ended {
                        session: self.session,
                        why: EndReason::Failed,
                        closing: Reply {
                            json: json!({"event": "closed", "notice": text}),
                            text,
                        },
                    }
                }
            };
            if let Some(event) = self.accept(event) {
                out.push(event);
            }
        }
        out
    }

    /// Closes through the normal quit path and waits up to `wait` for it to
    /// finish (use [`close_wait`], plus the longest request that may still
    /// be running). Returns the closing reply, or `None` if it did not
    /// finish in time; the lane's thread then goes on closing by itself.
    pub fn shutdown(mut self, wait: Duration) -> Option<Reply> {
        if self.ended {
            return None;
        }
        self.close();
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(event) => {
                    if let Some(LaneEvent::Ended { closing, .. }) = self.accept(event) {
                        return Some(closing);
                    }
                }
                Err(_) => return None,
            }
        }
    }

    fn accept(&mut self, event: LaneEvent) -> Option<LaneEvent> {
        if event.session() != self.session {
            self.stale += 1;
            return None;
        }
        match event {
            LaneEvent::Started { .. } => {
                self.started = true;
                Some(event)
            }
            // W3: not an answer; never matched against a request.
            LaneEvent::Notice { .. } => Some(event),
            LaneEvent::StartFailed { .. } | LaneEvent::Ended { .. } => {
                self.ended = true;
                self.waiting = None;
                self.to_worker = None;
                Some(event)
            }
            LaneEvent::Answer {
                session,
                request,
                result,
            } => {
                let Some((waited, cmd)) = self.waiting else {
                    self.stale += 1;
                    return None;
                };
                if request != waited {
                    self.stale += 1;
                    return None;
                }
                self.waiting = None;
                let result = match result {
                    Ok(reply) => match check_round(&cmd, self.last_round, &reply) {
                        Ok(round) => {
                            if round.is_some() {
                                self.last_round = round;
                            }
                            Ok(reply)
                        }
                        Err(problem) => {
                            self.stale += 1;
                            Err(problem)
                        }
                    },
                    Err(e) => Err(e),
                };
                Some(LaneEvent::Answer {
                    session,
                    request,
                    result,
                })
            }
        }
    }
}

impl Drop for FinderLane {
    /// Never leaves a session running: asks for the normal quit path. Does
    /// not wait, so a window never freezes; see [`FinderLane::shutdown`].
    fn drop(&mut self) {
        self.close();
    }
}

/// The round a reply to `cmd` must carry, given the last accepted round.
/// Returns the reply's round (to remember), or why it is refused.
fn check_round(cmd: &Command, last: Option<u64>, reply: &Reply) -> Result<Option<u64>, String> {
    let got = reply.json.get("round").and_then(|r| r.as_u64());
    let want = match cmd {
        Command::Start { .. } => Some(0),
        Command::Compare(_) => last.map(|r| r + 1),
        Command::Undo => last.and_then(|r| r.checked_sub(1)),
        Command::List(_) => last,
        // Replies without a round.
        _ => return Ok(None),
    };
    match (want, got) {
        (Some(w), Some(g)) if w == g => Ok(Some(g)),
        (w, g) => Err(format!(
            "A result arrived for the wrong round (expected {}, got {}); it was not used.",
            w.map_or("none".into(), |w| w.to_string()),
            g.map_or("none".into(), |g| g.to_string()),
        )),
    }
}

fn worker<S, F>(
    session: u64,
    starter: F,
    msgs: Receiver<Msg>,
    events: Sender<LaneEvent>,
    wake: impl Fn(),
) where
    S: LaneSession,
    F: FnOnce() -> Result<S, StartFailure>,
{
    let send = |event: LaneEvent| {
        // The caller may be gone; the session is still closed below.
        let _ = events.send(event);
        // A failing wake must not keep the session from being closed.
        let _ = catch_unwind(AssertUnwindSafe(&wake));
    };
    let mut run = match catch_unwind(AssertUnwindSafe(starter)) {
        Ok(Ok(run)) => run,
        Ok(Err(failure)) => {
            send(LaneEvent::StartFailed { session, failure });
            return;
        }
        Err(_) => {
            // How far the start got is unknown: the game may have started
            // and a temporary folder may exist. Reported as kept, never as
            // "nothing started".
            let text = STARTER_PANIC_NOTICE.to_string();
            send(LaneEvent::StartFailed {
                session,
                failure: StartFailure {
                    reason: "The finder stopped unexpectedly while starting.".into(),
                    closing: Some(Reply {
                        json: json!({
                            "event": "closed",
                            "notice": text,
                            "scratch_removed": false,
                        }),
                        text,
                    }),
                    diagnostics: None,
                    kept_log: None,
                },
            });
            return;
        }
    };
    // Everything between start and close is guarded, not only `run`, so a
    // panic anywhere here still ends in the one close below.
    let guarded = catch_unwind(AssertUnwindSafe(|| {
        send(LaneEvent::Started {
            session,
            reply: run.started(),
            owned: run.owned_paths(),
        });
        loop {
            // W3: freeze ticks run here, between requests, never during one.
            let wait = run.tick_due().map_or(IDLE_CHECK, |d| d.min(IDLE_CHECK));
            match msgs.recv_timeout(wait) {
                Ok(Msg::Run { request, cmd }) => {
                    match catch_unwind(AssertUnwindSafe(|| run.run(&cmd))) {
                        Ok(result) => send(LaneEvent::Answer {
                            session,
                            request,
                            result,
                        }),
                        Err(_) => {
                            send(LaneEvent::Answer {
                                session,
                                request,
                                result: Err("The finder stopped unexpectedly; the game is being \
                                         closed."
                                    .into()),
                            });
                            break EndReason::Failed;
                        }
                    }
                    if run.child_exited() {
                        break EndReason::ChildExited;
                    }
                }
                Ok(Msg::Close) => break EndReason::Asked,
                Err(RecvTimeoutError::Timeout) => {
                    if run.child_exited() {
                        break EndReason::ChildExited;
                    }
                    if let Some(reply) = run.tick() {
                        send(LaneEvent::Notice { session, reply });
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break EndReason::CallerGone,
            }
        }
    }));
    let why = guarded.unwrap_or(EndReason::Failed);
    let closing = catch_unwind(AssertUnwindSafe(|| run.close())).unwrap_or_else(|_| {
        let text = "The finder stopped unexpectedly while closing. Its scratch folder may \
                    still be there; nothing was deleted."
            .to_string();
        Reply {
            json: json!({"event": "closed", "notice": text}),
            text,
        }
    });
    send(LaneEvent::Ended {
        session,
        why,
        closing,
    });
}

/// What an earlier finder session left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leftover {
    /// A `session-*` folder in the scratch parent; `marked` when it holds
    /// the finder's marker file.
    ScratchSession { path: PathBuf, marked: bool },
    /// An `ewz-*` private bus folder in the runtime folder.
    BusFolder { path: PathBuf },
}

/// Lists folders earlier finder sessions left behind, leaving out `owned`
/// (folders of sessions running now). Read only: it lists names and reads
/// metadata without following links; nothing is opened, changed or removed.
/// A missing folder lists nothing; an unreadable one is an error.
pub fn leftovers(
    scratch_parent: &Path,
    runtime_dir: Option<&Path>,
    owned: &[PathBuf],
) -> Result<Vec<Leftover>, String> {
    let mut out = Vec::new();
    for path in folders_named(scratch_parent, SESSION_PREFIX)? {
        if owned.contains(&path) {
            continue;
        }
        let marked = std::fs::symlink_metadata(path.join(MARKER)).is_ok_and(|m| m.is_file());
        out.push(Leftover::ScratchSession { path, marked });
    }
    if let Some(runtime) = runtime_dir {
        for path in folders_named(runtime, RUNTIME_PREFIX)? {
            if !owned.contains(&path) {
                out.push(Leftover::BusFolder { path });
            }
        }
    }
    Ok(out)
}

/// Real folders (not links) in `dir` whose names start with `prefix`,
/// sorted.
fn folders_named(dir: &Path, prefix: &str) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot list {}: {e}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
        let named = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(prefix));
        // `file_type` does not follow links.
        if named && entry.file_type().is_ok_and(|t| t.is_dir()) {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests;
