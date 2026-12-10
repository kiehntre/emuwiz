//! Whether a game sits in (or just below) a folder with a usable `dosbox.conf`.
//!
//! The answer lists the game's folder and the folders above it, which blocks
//! for as long as a busy or sleeping disk takes. While drawing it is read on a
//! background worker and "no" is shown until it arrives; a held answer is
//! shown while it is read again. A thread that never draws reads it directly.
//!
//! The answer only chooses which explanation is shown. The DOSBox review does
//! its own complete check before anything can be started.

use eframe::egui;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const REMEMBERED: usize = 256;
/// One game on a stuck disk must not keep another game's answer waiting, but
/// stuck workers must not pile up either.
const MAX_WORKERS: usize = 4;
/// How long a held answer is shown before it is read again.
const REFRESH: Duration = Duration::from_secs(10);

type Read = fn(&Path) -> bool;

#[derive(Default)]
struct Answers {
    known: HashMap<PathBuf, (bool, Instant)>,
    pending: HashMap<PathBuf, Receiver<bool>>,
    context: Option<egui::Context>,
}

thread_local! {static ANSWERS: RefCell<Answers> = RefCell::default();}

/// Registers the drawing thread's repaint target and collects answers.
pub(crate) fn poll(context: &egui::Context) {
    ANSWERS.with_borrow_mut(|answers| {
        answers.collect();
        answers.context = Some(context.clone());
    });
}

/// Whether `path` belongs to a folder with a usable `dosbox.conf`.
pub(crate) fn has_one(path: &Path) -> bool {
    ANSWERS.with_borrow_mut(|answers| {
        answers.lookup(path, Instant::now(), |path| {
            // A game linked into the library by its folder is found through
            // the shared link gate, in the real folder the link leads to.
            matches!(
                archivefs_core::launch::locate_linked_dosbox_game(path),
                Ok(Some(_))
            ) || archivefs_core::launch::locate_dosbox_game_directory(path, None).is_some()
        })
    })
}

impl Answers {
    fn collect(&mut self) {
        let mut arrived = Vec::new();
        self.pending.retain(|path, result| match result.try_recv() {
            Ok(answer) => {
                arrived.push((path.clone(), answer));
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                arrived.push((path.clone(), false));
                false
            }
        });
        for (path, answer) in arrived {
            self.remember(path, answer);
        }
    }

    fn remember(&mut self, path: PathBuf, answer: bool) {
        if self.known.len() >= REMEMBERED {
            self.known.clear();
        }
        self.known.insert(path, (answer, Instant::now()));
    }

    fn lookup(&mut self, path: &Path, now: Instant, read: Read) -> bool {
        let Some(context) = self.context.clone() else {
            return read(path);
        };
        self.collect();
        let held = self.known.get(path).copied();
        let due = held.is_none_or(|(_, read_at)| now.saturating_duration_since(read_at) >= REFRESH);
        // Counted against the storage's reader budget; not started while
        // the storage is not answering.
        if due
            && !self.pending.contains_key(path)
            && self.pending.len() < MAX_WORKERS
            && let Some(permit) = crate::storage_gate::permit(path)
        {
            let (sender, result) = mpsc::channel();
            let target = path.to_path_buf();
            let shown = held.map(|(answer, _)| answer).unwrap_or(false);
            std::thread::spawn(move || {
                let _permit = permit;
                let answer = read(&target);
                let _ = sender.send(answer);
                // An unchanged answer needs no new frame.
                if answer != shown {
                    crate::emulator_setup::answers::arrived(&context);
                    context.request_repaint();
                }
            });
            self.pending.insert(path.to_path_buf(), result);
        }
        held.is_some_and(|(answer, _)| answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::mpsc::Sender;

    fn drawing() -> Answers {
        Answers {
            context: Some(egui::Context::default()),
            ..Default::default()
        }
    }

    fn settle(answers: &mut Answers) {
        for _ in 0..500 {
            answers.collect();
            if answers.pending.is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no answer arrived");
    }

    /// A disk that does not answer: the listing blocks until released.
    static STUCK: Mutex<Option<Receiver<()>>> = Mutex::new(None);
    fn stuck_disk(path: &Path) -> bool {
        if path.starts_with("/stuck") {
            let gate = STUCK.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.recv();
            }
        }
        true
    }

    #[test]
    fn a_stuck_disk_never_blocks_the_drawing_thread_or_another_game() {
        let (release, gate): (Sender<()>, _) = mpsc::channel();
        *STUCK.lock().unwrap() = Some(gate);
        let mut answers = drawing();
        let stuck = Path::new("/stuck/game.gba");
        let other = Path::new("/other/game.gba");
        // Reaching the next line at all is the point: nothing releases the
        // gate until the end of the test.
        for _ in 0..50 {
            assert!(!answers.lookup(stuck, Instant::now(), stuck_disk));
        }
        assert_eq!(answers.pending.len(), 1, "one worker per game");
        assert!(!answers.lookup(other, Instant::now(), stuck_disk));
        for _ in 0..500 {
            answers.collect();
            if answers.known.contains_key(other) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(answers.lookup(other, Instant::now(), stuck_disk));
        assert!(!answers.lookup(stuck, Instant::now(), stuck_disk));
        release.send(()).unwrap();
        settle(&mut answers);
        assert!(answers.lookup(stuck, Instant::now(), stuck_disk));
    }

    #[test]
    fn stuck_workers_are_bounded() {
        fn never(_: &Path) -> bool {
            std::thread::park_timeout(Duration::from_secs(2));
            false
        }
        let mut answers = drawing();
        for game in 0..20 {
            let path = PathBuf::from(format!("/g/{game}"));
            assert!(!answers.lookup(&path, Instant::now(), never));
        }
        assert_eq!(answers.pending.len(), MAX_WORKERS);
    }

    #[test]
    fn a_held_answer_is_shown_while_it_is_read_again() {
        let path = Path::new("/a/game.exe");
        let mut answers = drawing();
        assert!(!answers.lookup(path, Instant::now(), |_| true));
        settle(&mut answers);
        let now = Instant::now();
        assert!(answers.lookup(path, now, |_| unreachable!("not due yet")));
        assert!(answers.pending.is_empty());
        let later = now + REFRESH + Duration::from_secs(1);
        assert!(
            answers.lookup(path, later, |_| false),
            "the held answer stays until the new one arrives"
        );
        settle(&mut answers);
        assert!(!answers.lookup(path, Instant::now(), |_| true));
    }

    #[test]
    fn only_a_changed_answer_asks_for_a_new_frame() {
        let context = egui::Context::default();
        let mut answers = Answers {
            context: Some(context.clone()),
            ..Default::default()
        };
        let count = || crate::emulator_setup::answers::count(&context);
        let path = Path::new("/a/game.gba");
        assert!(!answers.lookup(path, Instant::now(), |_| false));
        settle(&mut answers);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(count(), 0, "\"no\" was already shown");
        let later = Instant::now() + REFRESH;
        assert!(!answers.lookup(path, later, |_| true));
        settle(&mut answers);
        for _ in 0..500 {
            if count() == 1 {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("a changed answer did not wake the interface");
    }

    #[test]
    fn a_thread_that_never_draws_reads_directly() {
        let mut background = Answers::default();
        assert!(background.lookup(Path::new("/a"), Instant::now(), |_| true));
        assert!(!background.lookup(Path::new("/a"), Instant::now(), |_| false));
        assert!(background.pending.is_empty() && background.known.is_empty());
    }
}
