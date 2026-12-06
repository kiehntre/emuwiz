//! Whether anything about a game may be sent to an online service, answered
//! off the UI thread.
//!
//! The answer ([`archivefs_core::scan_links::online_lookup_allowed`]) walks
//! the game's link chain and reads the game folders and the authorised
//! links. On a source that stopped answering any of that can block, so the
//! UI thread never asks it: the first time a game is asked about, a thread
//! of its own asks the child reader's `online` job (bounded, and run in the
//! child for storage that is not this computer's own), and every caller
//! reads the remembered answer. Until it is known the answer is
//! [`OnlineAnswer::Checking`], which callers treat as "not yet": nothing is
//! sent. An answer older than [`FRESH`] is asked again, and the old one
//! stands meanwhile for at most [`STANDS`].
//!
//! At most one question per game is out at a time, so a stalled source
//! keeps one thread waiting, never the window and never a queue of threads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use eframe::egui;

/// How long an answer is used without asking again (a link can be pointed
/// elsewhere, an authorisation withdrawn).
pub(crate) const FRESH: Duration = Duration::from_secs(2);
/// How long an older answer still stands while it is asked again.
pub(crate) const STANDS: Duration = Duration::from_secs(10);

/// Said while the answer is not known yet.
pub(crate) const CHECKING: &str = "EmuWiz is still checking whether this game may be looked up \
                                   online. Nothing has been sent; try again in a moment.";
/// Said when the storage did not answer the question.
pub(crate) const NO_ANSWER: &str = "The storage this game is on did not answer, so EmuWiz could \
                                    not check whether it may be looked up online. Nothing was \
                                    sent.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OnlineAnswer {
    Checking,
    Allowed,
    Refused(String),
}

impl OnlineAnswer {
    /// `Ok` only when it is known to be allowed; "still checking" is a
    /// refusal with [`CHECKING`] as its words.
    pub(crate) fn result(self) -> Result<(), String> {
        match self {
            Self::Allowed => Ok(()),
            Self::Checking => Err(CHECKING.into()),
            Self::Refused(why) => Err(why),
        }
    }
    /// A refusal worth recording as a step's failure: a real "no" with its
    /// own reason. "Still checking" and "the storage did not answer" are
    /// not: a step marked failed for them would not be tried again.
    pub(crate) fn refusal_to_record(self) -> Option<String> {
        match self {
            Self::Refused(why) if why != NO_ANSWER => Some(why),
            _ => None,
        }
    }
}

type Check = dyn Fn(&Path) -> Result<(), String> + Send + Sync;

#[derive(Default)]
struct Entry {
    answer: Option<(Result<(), String>, Instant)>,
    asking: bool,
}

pub(crate) struct Permissions {
    entries: Mutex<HashMap<PathBuf, Entry>>,
    check: Arc<Check>,
}

impl Permissions {
    pub(crate) fn new(check: impl Fn(&Path) -> Result<(), String> + Send + Sync + 'static) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            check: Arc::new(check),
        }
    }

    /// The remembered answer for `path`; asks (off this thread) when there
    /// is none or it is older than [`FRESH`]. Never waits.
    pub(crate) fn answer(self: &Arc<Self>, path: &Path) -> OnlineAnswer {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = entries.entry(path.to_path_buf()).or_default();
        let age = entry.answer.as_ref().map(|(_, at)| at.elapsed());
        if age.is_none_or(|age| age >= FRESH) && !entry.asking {
            entry.asking = true;
            let (permissions, path) = (Arc::clone(self), path.to_path_buf());
            let started = std::thread::Builder::new()
                .name("online-permission".into())
                .spawn(move || {
                    let check = Arc::clone(&permissions.check);
                    let answer =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&path)))
                            .unwrap_or_else(|_| Err(NO_ANSWER.into()));
                    {
                        let mut entries = permissions
                            .entries
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        let entry = entries.entry(path).or_default();
                        entry.answer = Some((answer, Instant::now()));
                        entry.asking = false;
                    }
                    if let Some(context) = CONTEXT.get() {
                        context.request_repaint();
                    }
                });
            if started.is_err() {
                entry.asking = false;
            }
        }
        match &entry.answer {
            Some((answer, at)) if at.elapsed() < STANDS => match answer {
                Ok(()) => OnlineAnswer::Allowed,
                Err(why) => OnlineAnswer::Refused(why.clone()),
            },
            _ => OnlineAnswer::Checking,
        }
    }
}

static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

/// Once, when the window is made: an answer that arrives asks for a frame.
pub(crate) fn attach(context: &egui::Context) {
    let _ = CONTEXT.set(context.clone());
}

/// The live question: the child reader's `online` job.
#[cfg_attr(test, allow(dead_code))]
fn live_check(path: &Path) -> Result<(), String> {
    use archivefs_core::source_availability::{Bounded, SourceProber};
    match SourceProber::live().job_bounded("online", &[], path, None) {
        Bounded::Answered(answer) => answer.map(|_| ()),
        _ => Err(NO_ANSWER.into()),
    }
}

#[cfg_attr(test, allow(dead_code))]
fn live() -> &'static Arc<Permissions> {
    static LIVE: OnceLock<Arc<Permissions>> = OnceLock::new();
    LIVE.get_or_init(|| Arc::new(Permissions::new(live_check)))
}

/// Whether anything about the game at `path` may be sent online now; see
/// the module documentation. Safe on the UI thread.
#[cfg(not(test))]
pub(crate) fn online_answer(path: &Path) -> OnlineAnswer {
    live().answer(path)
}

/// Unit tests of the pages ask synchronously (their games are fixtures on
/// the test's own disk); the off-thread asking is tested on [`Permissions`].
#[cfg(test)]
pub(crate) fn online_answer(path: &Path) -> OnlineAnswer {
    match archivefs_core::scan_links::online_lookup_allowed(path) {
        Ok(()) => OnlineAnswer::Allowed,
        Err(why) => OnlineAnswer::Refused(why),
    }
}

/// [`online_answer`] as a `Result`, "still checking" included in `Err`.
pub(crate) fn online_allowed(path: &Path) -> Result<(), String> {
    online_answer(path).result()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn settle(permissions: &Arc<Permissions>, path: &Path) -> OnlineAnswer {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let answer = permissions.answer(path);
            if answer != OnlineAnswer::Checking {
                return answer;
            }
            assert!(Instant::now() < until, "never answered");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_stalled_source_never_holds_the_asking_thread_and_nothing_is_allowed_meanwhile() {
        // The check blocks as a read of a source that stopped answering
        // does, until the test lets it go.
        let (release, stalled) = mpsc::channel::<()>();
        let stalled = Mutex::new(stalled);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let permissions = Arc::new(Permissions::new(move |_| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = stalled.lock().unwrap().recv();
            Err("refused".into())
        }));
        let path = Path::new("/library/linked game.st");
        for _ in 0..200 {
            let asked = Instant::now();
            let answer = permissions.answer(path);
            assert!(
                asked.elapsed() < Duration::from_millis(50),
                "the caller waited"
            );
            assert_eq!(answer, OnlineAnswer::Checking);
            assert_eq!(answer.result().unwrap_err(), CHECKING);
        }
        // One question out for that game, however often it is asked: wait
        // for the asking thread to start it, ask again, and it stays one.
        let until = Instant::now() + Duration::from_secs(30);
        while calls.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(Instant::now() < until, "the question was never asked");
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..200 {
            assert_eq!(permissions.answer(path), OnlineAnswer::Checking);
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        release.send(()).unwrap();
        assert_eq!(
            settle(&permissions, path),
            OnlineAnswer::Refused("refused".into())
        );
    }

    #[test]
    fn an_answer_is_reused_briefly_then_asked_again_and_a_change_is_seen() {
        let allowed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let now = Arc::clone(&allowed);
        let permissions = Arc::new(Permissions::new(move |_| {
            if now.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(())
            } else {
                Err("withdrawn".into())
            }
        }));
        let path = Path::new("/library/game.st");
        assert_eq!(settle(&permissions, path), OnlineAnswer::Allowed);
        allowed.store(false, std::sync::atomic::Ordering::SeqCst);
        // Within FRESH the answer stands.
        assert_eq!(permissions.answer(path), OnlineAnswer::Allowed);
        std::thread::sleep(FRESH + Duration::from_millis(50));
        let until = Instant::now() + Duration::from_secs(30);
        while permissions.answer(path) != OnlineAnswer::Refused("withdrawn".into()) {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn only_a_real_refusal_is_recorded_as_a_failure() {
        // Review of 8c19d2ac, (3): a timeout on an ordinary game must not
        // mark its cheat provider failed with the linked-game words.
        assert_eq!(OnlineAnswer::Checking.refusal_to_record(), None);
        assert_eq!(
            OnlineAnswer::Refused(NO_ANSWER.into()).refusal_to_record(),
            None
        );
        assert_eq!(OnlineAnswer::Allowed.refusal_to_record(), None);
        assert_eq!(
            OnlineAnswer::Refused("its link changed".into()).refusal_to_record(),
            Some("its link changed".into())
        );
    }

    #[test]
    fn a_check_that_panics_is_a_refusal_not_a_permission() {
        let permissions = Arc::new(Permissions::new(|_| panic!("reader broke")));
        assert_eq!(
            settle(&permissions, Path::new("/library/game.st")),
            OnlineAnswer::Refused(NO_ANSWER.into())
        );
    }
}
