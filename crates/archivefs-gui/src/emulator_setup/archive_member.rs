//! Whether the one game inside an archive is media of its recorded system,
//! or (BBC Micro) one valid disc the system's route starts.
//!
//! The answer decompresses a game file, so while drawing it is read on one
//! background worker and "no" is shown until it arrives. A thread that never
//! draws (the library's background checks) reads it directly. Answers are
//! remembered by path, size, modification time and system; staging repeats
//! the checks at Play.

use eframe::egui;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, SystemTime};

const REMEMBERED: usize = 256;

type Key = (PathBuf, u64, Option<SystemTime>, String);

#[derive(Default)]
struct Answers {
    known: HashMap<Key, bool>,
    pending: Option<(Key, Receiver<bool>)>,
    context: Option<egui::Context>,
}

thread_local! {static ANSWERS: RefCell<Answers> = RefCell::default();}

/// Registers the drawing thread's repaint target and collects an answer.
pub(crate) fn poll(context: &egui::Context) {
    ANSWERS.with_borrow_mut(|answers| {
        answers.collect();
        answers.context = Some(context.clone());
        if answers.pending.is_some() {
            context.request_repaint_after(Duration::from_millis(50));
        }
    });
}

/// Whether the game inside `path` shows it is a `platform` game.
pub(crate) fn shows_system(path: &Path, platform: &str) -> bool {
    use archivefs_core::archive_mount_stage as stage;
    // Only the formats and systems the route mounts are ever read.
    if !stage::is_amiga_disk_zip(path, platform)
        && (platform != archivefs_core::launch::unverified_media::ZX_PLATFORM
            || !stage::is_archive_mount_request(path, platform))
    {
        return false;
    }
    ask(path, platform, |path, platform| {
        stage::mounted_member_shows_system(path, platform)
    })
}

/// Whether `path` is a ZIP of one valid DFS disc, asked as BBC Micro. It does
/// not say which machine the disc is for: the Electron shares the structure.
pub(crate) fn is_bbc_disc(path: &Path, platform: &str) -> bool {
    if !is_bbc_zip(path, platform) {
        return false;
    }
    ask(path, platform, |path, platform| {
        // Read by the child reader, not this process, unless the ZIP is on
        // this computer's own disks.
        crate::storage_gate::waiting(|| {
            crate::storage_gate::job_says_yes("zipped-disc", &[platform], path)
        })
        .unwrap_or(false)
    })
}

/// A ZIP asked as BBC Micro, by name only; nothing is read.
pub(crate) fn is_bbc_zip(path: &Path, platform: &str) -> bool {
    platform == archivefs_core::launch::beebjit::PLATFORM_ID
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

fn ask(path: &Path, platform: &str, read: fn(&Path, &str) -> bool) -> bool {
    // Asked off this thread unless the file is on this computer's own
    // disks: "no" until its facts are known.
    let Some(facts) = crate::storage_gate::facts(path) else {
        return false;
    };
    let key = (
        path.to_path_buf(),
        facts.size,
        facts.modified_time(),
        platform.to_string(),
    );
    ANSWERS.with_borrow_mut(|answers| answers.lookup(key, read))
}

impl Answers {
    fn collect(&mut self) {
        let Some((_, result)) = &self.pending else {
            return;
        };
        let answer = match result.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => false,
        };
        if let Some((key, _)) = self.pending.take() {
            self.remember(key, answer);
        }
    }

    fn remember(&mut self, key: Key, answer: bool) {
        if self.known.len() >= REMEMBERED {
            self.known.clear();
        }
        self.known.insert(key, answer);
    }

    fn lookup(&mut self, key: Key, read: fn(&Path, &str) -> bool) -> bool {
        self.collect();
        if let Some(known) = self.known.get(&key) {
            return *known;
        }
        let Some(context) = self.context.clone() else {
            let answer = read(&key.0, &key.3);
            self.remember(key, answer);
            return answer;
        };
        // One archive is read at a time; a later selection waits its turn.
        if self.pending.is_none() {
            // Counted against the storage's reader budget; not started
            // while the storage is not answering.
            let Ok(permit) = crate::storage_gate::permit_for(&key.0, key.1) else {
                return false;
            };
            let (sender, result) = mpsc::channel();
            let (path, platform) = (key.0.clone(), key.3.clone());
            std::thread::spawn(move || {
                let _permit = permit;
                let _ = sender.send(read(&path, &platform));
                crate::emulator_setup::answers::arrived(&context);
                context.request_repaint();
            });
            self.pending = Some((key, result));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        (name.into(), 1, None, "ZX Spectrum".into())
    }

    #[test]
    fn a_drawing_thread_never_reads_and_a_background_thread_reads_directly() {
        fn off_thread(path: &Path, _: &str) -> bool {
            assert_ne!(std::thread::current().name(), Some("drawing"));
            path == Path::new("/a.7z")
        }
        std::thread::Builder::new()
            .name("drawing".into())
            .spawn(|| {
                let mut drawing = Answers {
                    context: Some(egui::Context::default()),
                    ..Default::default()
                };
                assert!(!drawing.lookup(key("/a.7z"), off_thread));
                for _ in 0..200 {
                    if drawing.lookup(key("/a.7z"), off_thread) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                panic!("no answer arrived");
            })
            .unwrap()
            .join()
            .unwrap();
        let mut background = Answers::default();
        assert!(background.lookup(key("/a.7z"), off_thread));
        assert!(!background.lookup(key("/b.7z"), off_thread));
        assert!(background.pending.is_none());
    }
}
