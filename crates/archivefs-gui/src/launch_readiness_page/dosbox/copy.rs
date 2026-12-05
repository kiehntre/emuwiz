//! "Make a copy": the copy of a linked DOS game's folder that
//! EmuWiz makes on a computer that cannot layer changes over it.
//!
//! The copy runs on a worker, never on the interface thread: the original
//! may be on slow or remote storage. Before any of it is read the shared
//! source prober (bounded, with its stuck-reader accounting) is asked
//! whether the game's storage answers; storage that does not answer is
//! refused at once and nothing is copied. The player sees the progress and
//! can cancel; a cancelled or failed copy keeps nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::launch::dosbox_folder_copy::{self, size_words};
use archivefs_core::launch::dosbox_overlay::GameOverlay;
use eframe::egui;

/// The button only copies; the game is started afterwards as usual.
pub(crate) const KEEP_LABEL: &str = "Make a copy";

/// Asks whether the storage holding `file` answers now. `Err` is a sentence.
pub(crate) type Availability = Box<dyn FnOnce(&Path) -> Result<(), String> + Send>;

/// The shared bounded prober's answer for `file`.
pub(crate) fn live_availability() -> Availability {
    Box::new(|file| {
        let seen = archivefs_core::source_availability::SourceProber::live().probe(file);
        if seen.availability.playable() {
            Ok(())
        } else {
            Err(format!(
                "The place this game is kept is not answering ({}), so no copy was started. \
                 Nothing was changed",
                seen.detail.trim_end_matches('.')
            ))
        }
    })
}

/// One running copy.
pub(crate) struct CopyJob {
    copied: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    done: Receiver<Result<PathBuf, String>>,
}

impl CopyJob {
    /// Starts copying `overlay`'s game folder on a worker. `file` is one
    /// file of the game (its `dosbox.conf`), asked about first.
    pub(crate) fn start(
        ctx: &egui::Context,
        overlay: GameOverlay,
        file: PathBuf,
        available: Availability,
    ) -> Self {
        let copied = Arc::new(AtomicU64::new(0));
        let total = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, done) = mpsc::channel();
        let (worker_copied, worker_total, worker_cancel) =
            (copied.clone(), total.clone(), cancel.clone());
        let ctx = ctx.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let repaint = ctx.clone();
            let result = available(&file).and_then(|()| {
                dosbox_folder_copy::keep_copy(
                    &overlay,
                    &|done, all| {
                        worker_copied.store(done, Ordering::Relaxed);
                        worker_total.store(all, Ordering::Relaxed);
                        repaint.request_repaint();
                    },
                    &worker_cancel,
                )
            });
            let _ = sender.send(result);
            ctx.request_repaint();
        });
        Self {
            copied,
            total,
            cancel,
            done,
        }
    }

    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// "340.0 MB of 1.2 GB copied".
    pub(crate) fn progress_words(&self) -> String {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return "Checking that the game's storage answers…".into();
        }
        format!(
            "{} of {} copied",
            size_words(self.copied.load(Ordering::Relaxed)),
            size_words(total)
        )
    }

    /// The fraction done, for a progress bar.
    pub(crate) fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return 0.0;
        }
        let done = self.copied.load(Ordering::Relaxed).min(total);
        let permille = u16::try_from(done.saturating_mul(1000) / total).unwrap_or(1000);
        f32::from(permille) / 1000.0
    }

    /// The outcome once the worker has ended: a sentence either way.
    pub(crate) fn finished(&self) -> Option<String> {
        match self.done.try_recv() {
            Ok(Ok(copy)) => Some(format!(
                "EmuWiz now keeps its own copy of this game in {}. The original folder was only \
                 read.",
                copy.display()
            )),
            Ok(Err(reason)) => Some(format!("{}.", reason.trim_end_matches('.'))),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(
                "The copy stopped unexpectedly. Nothing was kept and the original was not changed."
                    .into(),
            ),
        }
    }
}
