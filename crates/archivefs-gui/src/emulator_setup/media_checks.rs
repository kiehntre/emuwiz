//! What a game file's own bytes say about its system, its launch-only content
//! key, and whether the game inside an archive is one Play could start.
//!
//! All of them read the file (the key hashes up to 16 MiB), which blocks for as long
//! as a busy or sleeping disk takes. While drawing they are read on background
//! workers and the answer is "not known yet" until then; nothing may be
//! offered or started on that. A check that fails or takes too long says so,
//! allows nothing either, and can be asked for again. A thread that never draws (the library's
//! background checks) reads directly. An answer belongs to one path, size,
//! modification time and system, so one that arrives late never answers for
//! another game. Play and the launch itself read the file again.

use crate::gui_v2::launch_readiness_summary::known_unplayable::{self, KnownUnplayable};
use archivefs_core::launch::planning::ResolvedIdentity;
use archivefs_core::launch::unverified_media::{
    MediaSystemEvidence, media_system_evidence_cached, platform_media_identity,
};
use archivefs_core::{archive_mount_stage as stage, zip_cartridge_stage};
use eframe::egui;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

const REMEMBERED: usize = 512;
/// One game on a stuck disk must not keep another game waiting, but stuck
/// workers must not pile up either.
const MAX_WORKERS: usize = 4;
/// A game nobody has asked about for this long is not read further.
const ABANDONED: Duration = Duration::from_secs(5);
/// How long a check may take before the page says it has not finished. It
/// keeps running, and its answer is used if it still arrives.
const SLOW: Duration = Duration::from_secs(20);
/// How long an answer that can change by itself is used before it is read again.
const REFRESH: Duration = Duration::from_secs(5);
const SLOW_REASON: &str = "the disk has not answered yet";
const FAILED_REASON: &str = "the check stopped unexpectedly";

/// An answer, or why there is none yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Checked<T> {
    Known(T),
    Checking,
    /// Not an answer: nothing is known about the file.
    Failed(&'static str),
}

impl<T> Checked<T> {
    fn map<U>(self, with: impl FnOnce(T) -> Checked<U>) -> Checked<U> {
        match self {
            Checked::Known(value) => with(value),
            Checked::Checking => Checked::Checking,
            Checked::Failed(reason) => Checked::Failed(reason),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Question {
    System,
    Identity,
    /// [`archivefs_core::archive_mount_stage::mounted_member_fits`].
    Mounted,
    /// [`archivefs_core::zip_cartridge_stage::zip_cartridge_member_fits`].
    Cartridge,
    /// [`known_unplayable::inspect`]; the platform is not part of it.
    Unplayable,
    /// The file's size, date and kind; asked by path alone.
    Facts,
}

impl Question {
    /// An answer that can change while the file does not (Ratarmount may be
    /// installed): the held one is shown while it is read again.
    fn refreshes(self) -> bool {
        matches!(self, Self::Mounted | Self::Cartridge | Self::Facts)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    System(MediaSystemEvidence),
    Identity(Option<ResolvedIdentity>),
    Fits(Option<bool>),
    Unplayable(Option<KnownUnplayable>),
    Facts(Option<Facts>),
}

/// What the file system says about a path, links not followed. A read of it
/// waits for the disk like any other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Facts {
    len: u64,
    modified: Option<SystemTime>,
    pub(crate) is_file: bool,
    pub(crate) is_dir: bool,
}

impl Facts {
    fn read(path: &Path) -> Option<Self> {
        let metadata = std::fs::symlink_metadata(path).ok()?;
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            is_file: metadata.is_file(),
            is_dir: metadata.is_dir(),
        })
    }
}

type Stamp = (PathBuf, u64, Option<SystemTime>);
type Key = (Stamp, String, Question);
type Read = fn(&Path, &str, Question) -> Answer;

struct Job {
    result: Receiver<(Key, Answer)>,
    unanswered: Vec<Key>,
}

struct Waiting {
    since: Instant,
    last_asked: Instant,
}

#[derive(Default)]
struct Answers {
    known: HashMap<Key, (Answer, Instant)>,
    /// Asked since the last frame, not yet handed to a worker.
    wanted: Vec<Key>,
    jobs: HashMap<Stamp, Job>,
    waiting: HashMap<Stamp, Waiting>,
    failed: HashSet<Key>,
    /// One clone per live worker, including abandoned ones still blocked.
    workers: Arc<()>,
    context: Option<egui::Context>,
}

thread_local! {static ANSWERS: RefCell<Answers> = RefCell::default();}

/// Registers the drawing thread's repaint target, collects answers and hands
/// out what was asked while drawing the last frame.
pub(crate) fn poll(context: &egui::Context) {
    ANSWERS.with_borrow_mut(|answers| {
        answers.context = Some(context.clone());
        answers.collect();
        answers.start(Instant::now(), read);
    });
}

/// What the file says about its system.
pub(crate) fn system(path: &Path, platform: &str) -> Checked<MediaSystemEvidence> {
    about(
        path,
        platform,
        Question::System,
        MediaSystemEvidence::Silent,
        |answer| match answer {
            Answer::System(evidence) => Some(evidence),
            _ => None,
        },
    )
}

/// The file's launch-only identity.
pub(crate) fn identity(path: &Path, platform: &str) -> Checked<Option<ResolvedIdentity>> {
    about(
        path,
        platform,
        Question::Identity,
        None,
        |answer| match answer {
            Answer::Identity(identity) => Some(identity),
            _ => None,
        },
    )
}

/// Whether Play could mount this archive for `platform`; `None` when that
/// route does not apply to it (judged by name, nothing is read).
pub(crate) fn mounted(path: &Path, platform: &str) -> Checked<Option<bool>> {
    if !stage::is_archive_mount_request(path, platform) {
        return Checked::Known(None);
    }
    fits(path, platform, Question::Mounted)
}

/// Whether this archive holds one cartridge `platform`'s staging would
/// accept; `None` when that does not apply or could not be looked into.
pub(crate) fn cartridge(path: &Path, platform: &str) -> Checked<Option<bool>> {
    if !zip_cartridge_stage::is_zipped_cartridge_request(path, platform) {
        return Checked::Known(None);
    }
    fits(path, platform, Question::Cartridge)
}

/// [`zip_cartridge_stage::zip_cartridge_may_fit`], asked the same way.
pub(crate) fn cartridge_may_fit(path: &Path, platform: &str) -> Checked<bool> {
    let applies = zip_cartridge_stage::is_zipped_cartridge_request(path, platform);
    cartridge(path, platform).map(|fits| Checked::Known(applies && fits != Some(false)))
}

/// What the file's own cheap evidence says no check can make playable.
pub(crate) fn unplayable(path: &Path) -> Checked<Option<KnownUnplayable>> {
    about(
        path,
        "",
        Question::Unplayable,
        None,
        |answer| match answer {
            Answer::Unplayable(kind) => Some(kind),
            _ => None,
        },
    )
}

fn fits(path: &Path, platform: &str, question: Question) -> Checked<Option<bool>> {
    about(
        path,
        platform,
        question,
        Some(false),
        |answer| match answer {
            Answer::Fits(fits) => Some(fits),
            _ => None,
        },
    )
}

/// The person asked for `path` to be checked again.
pub(crate) fn retry(path: &Path) {
    ANSWERS.with_borrow_mut(|answers| answers.retry(path));
}

/// The file system's answer for `path`, `None` when it has no such file.
pub(crate) fn facts(path: &Path) -> Checked<Option<Facts>> {
    lookup((path.to_path_buf(), 0, None), "", Question::Facts).map(|answer| match answer {
        Answer::Facts(facts) => Checked::Known(facts),
        _ => Checked::Failed(FAILED_REASON),
    })
}

/// Asks `question` about the file as it is now; `missing` answers for no file.
fn about<T>(
    path: &Path,
    platform: &str,
    question: Question,
    missing: T,
    wanted: impl FnOnce(Answer) -> Option<T>,
) -> Checked<T> {
    facts(path).map(|facts| {
        let Some(facts) = facts else {
            return Checked::Known(missing);
        };
        let stamp = (path.to_path_buf(), facts.len, facts.modified);
        lookup(stamp, platform, question)
            .map(|answer| wanted(answer).map_or(Checked::Failed(FAILED_REASON), Checked::Known))
    })
}

fn lookup(stamp: Stamp, platform: &str, question: Question) -> Checked<Answer> {
    ANSWERS.with_borrow_mut(|answers| {
        answers.lookup(
            (stamp, platform.to_string(), question),
            Instant::now(),
            read,
        )
    })
}

fn read(path: &Path, platform: &str, question: Question) -> Answer {
    match question {
        Question::System => Answer::System(media_system_evidence_cached(path, platform)),
        Question::Identity => Answer::Identity(platform_media_identity(path, platform)),
        Question::Mounted => Answer::Fits(stage::mounted_member_fits(path, platform)),
        Question::Cartridge => Answer::Fits(zip_cartridge_stage::zip_cartridge_member_fits(
            path, platform,
        )),
        Question::Unplayable => Answer::Unplayable(known_unplayable::inspect(path)),
        Question::Facts => Answer::Facts(Facts::read(path)),
    }
}

impl Answers {
    fn lookup(&mut self, key: Key, now: Instant, read: Read) -> Checked<Answer> {
        let Some(context) = self.context.clone() else {
            return Checked::Known(read(&key.0.0, &key.1, key.2));
        };
        self.collect();
        let held = self.known.get(&key).cloned();
        if let Some((answer, read_at)) = &held
            && !(key.2.refreshes() && now.saturating_duration_since(*read_at) >= REFRESH)
        {
            return Checked::Known(answer.clone());
        }
        let waiting = self.waiting.entry(key.0.clone()).or_insert(Waiting {
            since: now,
            last_asked: now,
        });
        waiting.last_asked = now;
        let slow = now.saturating_duration_since(waiting.since) >= SLOW;
        if held.is_none() && self.failed.contains(&key) {
            return Checked::Failed(FAILED_REASON);
        }
        // One worker per file; what it was not given is asked for again.
        if !self.jobs.contains_key(&key.0) && !self.wanted.contains(&key) {
            self.wanted.push(key);
            context.request_repaint();
        }
        match held {
            Some((answer, _)) => Checked::Known(answer),
            None if slow => Checked::Failed(SLOW_REASON),
            None => Checked::Checking,
        }
    }

    fn retry(&mut self, path: &Path) {
        self.failed.retain(|key| key.0.0 != path);
        // A read that is still running is kept, not started a second time.
        self.waiting.retain(|stamp, _| stamp.0 != path);
    }

    fn collect(&mut self) {
        let mut finished = Vec::new();
        for (stamp, job) in &mut self.jobs {
            loop {
                match job.result.try_recv() {
                    Ok((key, answer)) => {
                        job.unanswered.retain(|asked| *asked != key);
                        if self.known.len() >= REMEMBERED {
                            self.known.clear();
                        }
                        self.known.insert(key, (answer, Instant::now()));
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished.push(stamp.clone());
                        break;
                    }
                }
            }
        }
        for stamp in finished {
            let died = self.jobs.remove(&stamp).map(|job| job.unanswered);
            match died {
                // The worker died before answering these.
                Some(keys) if !keys.is_empty() => self.failed.extend(keys),
                _ => {
                    self.waiting.remove(&stamp);
                }
            }
        }
    }

    fn start(&mut self, now: Instant, read: Read) {
        self.waiting
            .retain(|_, w| now.saturating_duration_since(w.last_asked) < ABANDONED);
        // Dropping the receiver stops its worker before the next question.
        let waiting = &self.waiting;
        self.jobs.retain(|stamp, _| waiting.contains_key(stamp));
        // A failed check is asked for again when the game is next chosen.
        self.failed.retain(|key| waiting.contains_key(&key.0));
        let Some(context) = self.context.clone() else {
            return;
        };
        let mut files: Vec<(Stamp, Vec<Key>)> = Vec::new();
        for key in std::mem::take(&mut self.wanted) {
            match files.iter_mut().find(|(stamp, _)| *stamp == key.0) {
                Some((_, keys)) => keys.push(key),
                None => files.push((key.0.clone(), vec![key])),
            }
        }
        for (stamp, keys) in files {
            // Without a free worker the question is dropped: whoever still
            // needs it asks again when the input is next built.
            if Arc::strong_count(&self.workers) > MAX_WORKERS
                || self.jobs.contains_key(&stamp)
                || !self.waiting.contains_key(&stamp)
            {
                continue;
            }
            let (sender, result) = mpsc::channel();
            let (worker, context, unanswered) =
                (self.workers.clone(), context.clone(), keys.clone());
            let held: Vec<Option<Answer>> = keys
                .iter()
                .map(|key| self.known.get(key).map(|(answer, _)| answer.clone()))
                .collect();
            std::thread::spawn(move || {
                // Also when a read panics, so the failure is shown.
                let mut wake = Wake(Some(context));
                let _worker = worker;
                let sender = sender;
                let mut news = false;
                for (key, held) in keys.into_iter().zip(held) {
                    let answer = read(&key.0.0, &key.1, key.2);
                    news |= held.as_ref() != Some(&answer);
                    if sender.send((key, answer)).is_err() {
                        return;
                    }
                }
                // Unchanged answers need no new frame.
                if !news {
                    wake.0 = None;
                }
            });
            self.jobs.insert(stamp, Job { result, unanswered });
        }
    }
}

/// Wakes the interface once the worker's channel has closed.
struct Wake(Option<egui::Context>);

impl Drop for Wake {
    fn drop(&mut self) {
        if let Some(context) = &self.0 {
            crate::emulator_setup::answers::arrived(context);
            context.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn drawing() -> Answers {
        Answers {
            context: Some(egui::Context::default()),
            ..Default::default()
        }
    }

    fn key(path: &str, size: u64) -> Key {
        ((path.into(), size, None), "SNES".into(), Question::System)
    }

    fn settle(answers: &mut Answers, read: Read) {
        for _ in 0..500 {
            answers.start(Instant::now(), read);
            answers.collect();
            if answers.jobs.is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no answer arrived");
    }

    fn named(path: &Path, _: &str, _: Question) -> Answer {
        assert_ne!(std::thread::current().name(), Some("drawing"));
        Answer::System(if path.starts_with("/nes") {
            MediaSystemEvidence::Contradicts("NES")
        } else {
            MediaSystemEvidence::Agrees
        })
    }

    #[test]
    fn a_drawing_thread_never_reads_and_a_background_thread_reads_directly() {
        std::thread::Builder::new()
            .name("drawing".into())
            .spawn(|| {
                let mut answers = drawing();
                let now = Instant::now();
                assert_eq!(answers.lookup(key("/a", 1), now, named), Checked::Checking);
                settle(&mut answers, named);
                assert_eq!(
                    answers.lookup(key("/a", 1), now, named),
                    Checked::Known(Answer::System(MediaSystemEvidence::Agrees))
                );
            })
            .unwrap()
            .join()
            .unwrap();
        let mut background = Answers::default();
        assert!(matches!(
            background.lookup(key("/a", 1), Instant::now(), named),
            Checked::Known(_)
        ));
        assert!(background.wanted.is_empty());
    }

    /// Runs `with` on a thread that draws, with no answers yet.
    fn while_drawing(with: impl FnOnce() + Send + 'static) {
        std::thread::spawn(|| {
            ANSWERS.with_borrow_mut(|answers| answers.context = Some(egui::Context::default()));
            with();
        })
        .join()
        .unwrap();
    }

    fn until_known<T: std::fmt::Debug>(ask: impl Fn() -> Checked<T>) -> T {
        for _ in 0..500 {
            if let Checked::Known(answer) = ask() {
                return answer;
            }
            ANSWERS.with_borrow_mut(|answers| {
                answers.collect();
                answers.start(Instant::now(), read);
            });
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no answer arrived");
    }

    /// Status reads wait for the disk too: before the first worker answers,
    /// not even the file's size is known, and nothing else has been asked.
    #[test]
    fn a_drawing_thread_learns_the_files_size_and_kind_from_a_worker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.nes");
        std::fs::write(&path, b"NES\x1a").unwrap();
        while_drawing(move || {
            assert_eq!(system(&path, "NES"), Checked::Checking);
            assert_eq!(identity(&path, "NES"), Checked::Checking);
            assert!(!crate::emulator_setup::catalogued_content_shape_ok(
                archivefs_core::ArchiveKind::ArcadeSetDirectory,
                &path
            ));
            ANSWERS.with_borrow(|answers| {
                assert!(answers.known.is_empty());
                assert_eq!(answers.wanted.len(), 1);
                assert_eq!(answers.wanted[0].2, Question::Facts);
            });
            assert!(until_known(|| facts(&path)).is_some_and(|facts| facts.is_file));
            assert!(until_known(|| facts(path.parent().unwrap())).is_some_and(|f| f.is_dir));
            let gone = path.with_extension("gone");
            assert_eq!(until_known(|| facts(&gone)), None);
            assert_eq!(
                system(&gone, "NES"),
                Checked::Known(MediaSystemEvidence::Silent)
            );
        });
    }

    /// A replaced file is a new question: the old answer is never its answer.
    #[test]
    fn a_replaced_file_is_checked_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pkg");
        std::fs::write(&path, [0x7f, b'P', b'K', b'G', 0x80, 0, 0, 1]).unwrap();
        while_drawing(move || {
            assert_eq!(
                until_known(|| unplayable(&path)),
                Some(KnownUnplayable::Ps3Package)
            );
            std::fs::write(&path, b"not a package at all").unwrap();
            // As when the held facts are due to be read again.
            ANSWERS.with_borrow_mut(|answers| {
                for (key, (_, read_at)) in &mut answers.known {
                    if key.2 == Question::Facts {
                        *read_at = Instant::now().checked_sub(REFRESH * 2).unwrap();
                    }
                }
            });
            let mut answer = unplayable(&path);
            for _ in 0..500 {
                ANSWERS.with_borrow_mut(|answers| {
                    answers.collect();
                    answers.start(Instant::now(), read);
                });
                answer = unplayable(&path);
                if answer == Checked::Known(None) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(answer, Checked::Known(None));
        });
    }

    #[test]
    fn a_late_answer_only_answers_for_its_own_unchanged_file() {
        let mut answers = drawing();
        let now = Instant::now();
        assert_eq!(
            answers.lookup(key("/nes/a", 1), now, named),
            Checked::Checking
        );
        // The person has moved on; the first answer arrives afterwards.
        answers.start(now, named);
        assert_eq!(answers.lookup(key("/b", 1), now, named), Checked::Checking);
        settle(&mut answers, named);
        assert_eq!(
            answers.lookup(key("/b", 1), now, named),
            Checked::Known(Answer::System(MediaSystemEvidence::Agrees))
        );
        assert_eq!(
            answers.lookup(key("/nes/a", 1), now, named),
            Checked::Known(Answer::System(MediaSystemEvidence::Contradicts("NES")))
        );
        assert_eq!(
            answers.lookup(key("/nes/a", 2), now, named),
            Checked::Checking,
            "the same path with another size is another question"
        );
    }

    #[test]
    fn a_failed_worker_leaves_the_question_unanswered() {
        fn fails(_: &Path, _: &str, _: Question) -> Answer {
            panic!("the disk went away")
        }
        let mut answers = drawing();
        let now = Instant::now();
        assert_eq!(answers.lookup(key("/a", 1), now, fails), Checked::Checking);
        settle(&mut answers, fails);
        for _ in 0..3 {
            assert_eq!(
                answers.lookup(key("/a", 1), now, named),
                Checked::Failed(FAILED_REASON)
            );
            answers.start(now, named);
            assert!(answers.jobs.is_empty(), "not tried again by itself");
        }
        answers.retry(Path::new("/a"));
        assert_eq!(answers.lookup(key("/a", 1), now, named), Checked::Checking);
        settle(&mut answers, named);
        assert!(matches!(
            answers.lookup(key("/a", 1), now, named),
            Checked::Known(_)
        ));
    }

    static STUCK: Mutex<Option<Receiver<()>>> = Mutex::new(None);
    fn stuck(path: &Path, platform: &str, question: Question) -> Answer {
        if path.starts_with("/stuck") {
            let gate = STUCK.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.recv();
            }
        }
        named(path, platform, question)
    }

    #[test]
    fn a_stuck_disk_blocks_nobody_and_an_abandoned_game_is_read_no_further() {
        let (release, gate) = mpsc::channel::<()>();
        *STUCK.lock().unwrap() = Some(gate);
        let mut answers = drawing();
        let now = Instant::now();
        answers.lookup(key("/stuck/a", 1), now, stuck);
        answers.lookup(
            (key("/stuck/a", 1).0, "SNES".into(), Question::Identity),
            now,
            stuck,
        );
        answers.start(now, stuck);
        answers.lookup(key("/other", 1), now, stuck);
        answers.start(now, stuck);
        for _ in 0..500 {
            answers.collect();
            if answers.known.contains_key(&key("/other", 1)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(answers.known.contains_key(&key("/other", 1)));
        assert_eq!(
            answers.lookup(key("/stuck/a", 1), now, stuck),
            Checked::Checking
        );
        assert_eq!(
            answers.lookup(key("/stuck/a", 1), now + SLOW, stuck),
            Checked::Failed(SLOW_REASON)
        );
        // Asked again, the read still running is not started a second time.
        answers.retry(Path::new("/stuck/a"));
        assert_eq!(
            answers.lookup(key("/stuck/a", 1), now + SLOW, stuck),
            Checked::Checking
        );
        answers.start(now + SLOW, stuck);
        assert_eq!(answers.jobs.len(), 1);
        // Selected something else: the job is let go, its worker still counts.
        answers.start(now + SLOW + ABANDONED, stuck);
        assert!(answers.jobs.is_empty());
        drop(release);
        for _ in 0..500 {
            if Arc::strong_count(&answers.workers) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(Arc::strong_count(&answers.workers), 1, "the worker stopped");
        answers.collect();
        assert!(!answers.known.contains_key(&key("/stuck/a", 1)));
    }

    #[test]
    fn an_answer_that_can_change_is_shown_while_it_is_read_again() {
        fn no(_: &Path, _: &str, _: Question) -> Answer {
            Answer::Fits(Some(false))
        }
        fn yes(_: &Path, _: &str, _: Question) -> Answer {
            Answer::Fits(Some(true))
        }
        let mut answers = drawing();
        let asked = (key("/a.zip", 1).0, "SNES".to_string(), Question::Cartridge);
        answers.lookup(asked.clone(), Instant::now(), no);
        settle(&mut answers, no);
        let later = Instant::now() + REFRESH;
        assert_eq!(
            answers.lookup(asked.clone(), later, yes),
            Checked::Known(Answer::Fits(Some(false)))
        );
        answers.start(later, yes);
        settle(&mut answers, yes);
        assert_eq!(
            answers.lookup(asked, Instant::now(), yes),
            Checked::Known(Answer::Fits(Some(true)))
        );
    }

    #[test]
    fn stuck_workers_do_not_pile_up() {
        fn blocks(_: &Path, _: &str, _: Question) -> Answer {
            std::thread::sleep(Duration::from_millis(300));
            Answer::System(MediaSystemEvidence::Silent)
        }
        let mut answers = drawing();
        let now = Instant::now();
        for game in 0..MAX_WORKERS + 3 {
            answers.lookup(key(&format!("/g{game}"), 1), now, blocks);
            answers.start(now, blocks);
        }
        assert_eq!(answers.jobs.len(), MAX_WORKERS);
    }
}
