//! What a library row's launch request needs from the shared link gate,
//! worked out once per row on a worker, never while drawing (review B1 of
//! #776). Following a library link and opening its real file can block on
//! storage that stopped answering, and a row on this computer's own disks
//! can lead through a folder link to such storage, so even a local row is
//! not resolved on the drawing thread.
//!
//! The drawing thread is handed what is held: nothing the first time (no
//! request is offered yet), then the answer, looked at again every few
//! seconds with the held answer handed over meanwhile. One worker per row
//! at most: a worker that never comes back is not started again, and the
//! row offers nothing until it does. Each worker holds a storage permit
//! (`storage_gate::permit`), so it counts against the shared reader budget
//! and the window keeps looking while it is out. The click-time checks in
//! core resolve the row again; nothing here is trusted at launch.

use archivefs_core::launch::linked_content::{self, LaunchContent};
use archivefs_core::launch::process_spawn::CapturedFileIdentity;
use eframe::egui;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// The row resolved through the shared link gate.
#[derive(Debug)]
pub(crate) struct RowLink {
    /// The row resolved for emulators handed the real path.
    pub(crate) content: Result<LaunchContent, String>,
    /// Whether the resolved path is a folder.
    pub(crate) real_is_dir: bool,
    /// The game file's identity for a launch request: bound through the
    /// link gate for a linked row, otherwise a regular file that is not a
    /// link. `None` when it cannot be offered.
    pub(crate) identity: Option<CapturedFileIdentity>,
    /// The shared link gate's answer for a linked row (`None`: not linked).
    pub(crate) linked_identity: Option<Result<CapturedFileIdentity, String>>,
}

/// While drawing: the identity an offered launch request records, from the
/// held answer. A linked row's comes from the link gate; any other row's
/// from `capture` (the adapter's own check of a plain file, as before).
/// Until the answer is known the request is not offered yet.
pub(crate) fn offered(
    path: &Path,
    capture: fn(&Path) -> Result<CapturedFileIdentity, String>,
) -> Result<CapturedFileIdentity, String> {
    let link = row_link(path).ok_or_else(|| CHECKING.to_owned())?;
    match &link.linked_identity {
        Some(linked) => linked.clone(),
        None => capture(path),
    }
}

/// Shown while a row's answer is being worked out.
pub(crate) const CHECKING: &str = "Checking this game's file.";

/// How long an answer stands before it is looked at again.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// Rows remembered at most (a page shows one game at a time).
const REMEMBERED: usize = 64;

enum Slot {
    Known(Instant, Arc<RowLink>),
    Asking(Option<Arc<RowLink>>, mpsc::Receiver<RowLink>),
}

thread_local! {
    static SLOTS: RefCell<HashMap<PathBuf, Slot>> = RefCell::new(HashMap::new());
    /// Rows whose last look on this thread was handed nothing yet.
    static PENDING: RefCell<std::collections::HashSet<PathBuf>> =
        RefCell::new(std::collections::HashSet::new());
}

/// Whether the last look at `path` on this thread was handed nothing yet:
/// a Play that needs the answer waits for it instead of being refused.
pub(crate) fn pending(path: &Path) -> bool {
    PENDING.with(|pending| pending.borrow().contains(path))
}

/// The window an answer asks for a new frame.
static WINDOW: Mutex<Option<egui::Context>> = Mutex::new(None);

/// Called when the window is made (`storage_gate::wake`) and while drawing
/// the launch page: answers ask this window to draw again when they are in.
pub(crate) fn remember_window(context: &egui::Context) {
    *WINDOW
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(context.clone());
}

/// For drawing: the held answer for `path`, asked for when there is none
/// or it is old. Never reads the row on this thread.
pub(crate) fn row_link(path: &Path) -> Option<Arc<RowLink>> {
    row_link_with(path, read)
}

/// [`row_link`] with the reading done by `reader` (tests stall it).
pub(crate) fn row_link_with(path: &Path, reader: fn(&Path) -> RowLink) -> Option<Arc<RowLink>> {
    // A background worker (inside `storage_gate::waiting`) may read itself.
    if crate::storage_gate::may_wait() {
        return Some(Arc::new(reader(path)));
    }
    let answer = held_or_ask(path, reader);
    PENDING.with(|pending| {
        let mut pending = pending.borrow_mut();
        if answer.is_none() {
            if pending.len() >= REMEMBERED {
                pending.clear();
            }
            pending.insert(path.to_path_buf());
        } else {
            pending.remove(path);
        }
    });
    answer
}

fn held_or_ask(path: &Path, reader: fn(&Path) -> RowLink) -> Option<Arc<RowLink>> {
    SLOTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        let (answer, slot) = match slots.remove(path) {
            Some(Slot::Known(at, found)) if at.elapsed() < LOOK_AGAIN => {
                (Some(Arc::clone(&found)), Some(Slot::Known(at, found)))
            }
            Some(Slot::Known(at, found)) => {
                // Looked at again; the held answer stands meanwhile, and
                // also while no worker may be started yet.
                let slot = ask(path, Some(Arc::clone(&found)), reader)
                    .unwrap_or(Slot::Known(at, Arc::clone(&found)));
                (Some(found), Some(slot))
            }
            Some(Slot::Asking(held, answers)) => match answers.try_recv() {
                Ok(found) => {
                    let found = Arc::new(found);
                    (
                        Some(Arc::clone(&found)),
                        Some(Slot::Known(Instant::now(), found)),
                    )
                }
                // Still out (perhaps for good): never a second worker.
                Err(mpsc::TryRecvError::Empty) => (held.clone(), Some(Slot::Asking(held, answers))),
                // The worker ended without an answer: asked again next time.
                Err(mpsc::TryRecvError::Disconnected) => (held, None),
            },
            None => (None, ask(path, None, reader)),
        };
        if let Some(slot) = slot {
            if slots.len() >= REMEMBERED {
                slots.retain(|_, slot| matches!(slot, Slot::Asking(..)));
            }
            slots.insert(path.to_path_buf(), slot);
        }
        answer
    })
}

/// Starts the one worker for `path`, holding a storage permit; `None` (asked
/// again next time) while the storage is being asked or is not answering.
fn ask(path: &Path, held: Option<Arc<RowLink>>, reader: fn(&Path) -> RowLink) -> Option<Slot> {
    let permit = crate::storage_gate::permit(path)?;
    let (sender, answers) = mpsc::channel();
    let row = path.to_path_buf();
    std::thread::Builder::new()
        .name("launch-row-link".into())
        .spawn(move || {
            let _permit = permit;
            let found = reader(&row);
            let _ = sender.send(found);
            let window = WINDOW
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(window) = window {
                window.request_repaint();
            }
        })
        .ok()?;
    Some(Slot::Asking(held, answers))
}

/// The answer, read now. Only on a worker.
pub(crate) fn read(path: &Path) -> RowLink {
    let content = linked_content::resolve_launch_content(path);
    let real_is_dir = content
        .as_ref()
        .is_ok_and(|content| std::fs::symlink_metadata(&content.real).is_ok_and(|m| m.is_dir()));
    let linked_identity = linked_content::linked_file_identity(path);
    let identity = match linked_identity.clone() {
        Some(linked) => linked.ok(),
        None => std::fs::symlink_metadata(path)
            .ok()
            .filter(|metadata| metadata.file_type().is_file())
            .map(|metadata| CapturedFileIdentity::capture(&metadata)),
    };
    RowLink {
        content,
        real_is_dir,
        identity,
        linked_identity,
    }
}

#[cfg(test)]
#[path = "row_link_tests.rs"]
mod tests;
