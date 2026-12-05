//! The interface's side of the one shared storage watch
//! ([`archivefs_core::source_availability::StorageWatch`]).
//!
//! Storage that is not one of this computer's own disks can stop answering
//! at any moment, also just after it answered. So nothing here waits:
//! the interface thread asks for a file's facts or for what a read found
//! and is handed what is held, and everything that starts a reader by
//! itself asks for a permit first and is counted against the one reader
//! budget. Files on local disks are looked at in place, as they always were.

use archivefs_core::source_availability::{
    Availability, Bounded, FileFacts, Held, Permit, ProbeResult, Refused, StorageWatch,
};
use eframe::egui;
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

pub(crate) fn watch() -> &'static StorageWatch {
    StorageWatch::shared()
}

/// Once, when the window is made: answers that were pending ask it for a
/// new frame, and a stop signal closes it (see `crate::shutdown`).
pub(crate) fn attach(context: &egui::Context) {
    wake(context);
    crate::shutdown::attach(context);
}

/// Answers that were pending ask this window for a new frame.
pub(crate) fn wake(context: &egui::Context) {
    let waking = context.clone();
    watch().set_waker(move || {
        crate::emulator_setup::answers::arrived(&waking);
        waking.request_repaint();
    });
    // A reader that is overdue is noticed when its mount is next looked
    // at: while any reader is out, the window looks once a second, so a
    // card on storage that stopped after its check says so by itself.
    let looking = context.clone();
    let _ = std::thread::Builder::new()
        .name("storage-watch-clock".into())
        .spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if watch().readers() > 0 {
                    looking.request_repaint();
                }
            }
        });
}

/// Before a worker thread reads `path` by itself: `None` when the file's
/// storage is not answering, is still being asked, or already holds as many
/// readers as it may. Move the permit into the thread.
pub(crate) fn permit(path: &Path) -> Option<Permit> {
    watch().permit(path, 0).ok()
}

/// For a worker thread, before it reads `path`: waits (a few seconds at
/// most, reading nothing) while the storage is being asked whether it
/// answers, then hands over the permit or says why not.
pub(crate) fn permit_waiting(path: &Path, bytes: u64) -> Result<Permit, Refused> {
    let until = Instant::now() + std::time::Duration::from_secs(8);
    loop {
        match watch().permit(path, bytes) {
            Err(Refused::Checking) if Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            answer => return answer,
        }
    }
}

/// The same, for a read of about `bytes`, and saying why not.
pub(crate) fn permit_for(path: &Path, bytes: u64) -> Result<Permit, Refused> {
    watch().permit(path, bytes)
}

thread_local! {
    /// Set on a background worker that holds a permit for the file it
    /// checks: it may wait for a bounded answer instead of being told
    /// "not known yet".
    static MAY_WAIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `work` as a background worker that may wait for bounded answers.
/// Never on the interface thread.
pub(crate) fn waiting<T>(work: impl FnOnce() -> T) -> T {
    let before = MAY_WAIT.replace(true);
    let done = work();
    MAY_WAIT.set(before);
    done
}

fn stat(path: &Path, follow: bool) -> Option<FileFacts> {
    if MAY_WAIT.get() {
        return watch().stat_waiting(path, follow).answered();
    }
    watch().stat(path, follow).known()?.answered()
}

/// The facts of `path`, links not followed, without waiting for storage
/// that may not answer: `None` while they are being asked for, and when
/// there is no such file or no answer.
pub(crate) fn facts(path: &Path) -> Option<FileFacts> {
    stat(path, false)
}

/// The same, of what `path` leads to.
pub(crate) fn facts_followed(path: &Path) -> Option<FileFacts> {
    stat(path, true)
}

/// Size and modification time, links not followed: what the readiness
/// caches stamp a file with.
pub(crate) fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let facts = facts(path)?;
    Some((facts.size, facts.modified_time()?))
}

/// What `compute` finds in the file, read off this thread unless the file
/// is local, and not read again while the file is unchanged. `None` until
/// it is known, and when the storage is not answering.
pub(crate) fn found<T: Send + Sync + 'static>(
    kind: &'static str,
    path: &Path,
    also: u64,
    compute: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<Arc<T>> {
    if MAY_WAIT.get() {
        return watch().found_waiting(kind, path, also, compute).answered();
    }
    match watch().found(kind, path, also, compute) {
        Held::Known(Bounded::Answered(found)) => Some(found),
        _ => None,
    }
}

/// The answer of one of the child reader's named jobs over the file
/// (`archivefs_core::source_availability::JOBS`): run in the child reader,
/// never inside this process, unless the file is on this computer's own
/// disks, and not run again while the file is unchanged. `None` until it
/// is known, and when the storage is not answering.
pub(crate) fn job(
    name: &'static str,
    arguments: &[&str],
    path: &Path,
) -> Option<Arc<Result<Vec<u8>, String>>> {
    if MAY_WAIT.get() {
        return watch().job_waiting(name, arguments, path, None).answered();
    }
    match watch().job(name, arguments, path) {
        Held::Known(Bounded::Answered(found)) => Some(found),
        _ => None,
    }
}

/// A job that answers yes or no.
pub(crate) fn job_says_yes(name: &'static str, arguments: &[&str], path: &Path) -> Option<bool> {
    Some(matches!(&*job(name, arguments, path)?, Ok(answer) if answer.as_slice() == [1]))
}

/// [`found`], for a cheap look whose answer also depends on local state
/// that can change while the file does not: looked at again every few
/// seconds, with the held answer handed over meanwhile.
pub(crate) fn looked<T: Send + Sync + 'static>(
    kind: &'static str,
    path: &Path,
    also: u64,
    compute: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<Arc<T>> {
    if MAY_WAIT.get() {
        return Some(Arc::new(compute(path)));
    }
    match watch().found_within(kind, path, also, Some(LOOK_AGAIN), compute) {
        Held::Known(Bounded::Answered(found)) => Some(found),
        _ => None,
    }
}

const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether `path` is read in place, as it always was: it is on this
/// computer's own disks.
pub(crate) fn in_place(path: &Path) -> bool {
    watch().is_local(path)
}

/// Anything else an answer depends on, for [`found`]'s `also`.
pub(crate) fn also(value: &impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Whether a game's storage is delivering its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    Open,
    Checking,
    Refused(ProbeResult),
}

fn source_of(answer: Held<ProbeResult>) -> Source {
    match answer {
        Held::Pending => Source::Checking,
        Held::Known(result) if result.availability.playable() => Source::Open,
        Held::Known(result) => Source::Refused(result),
    }
}

/// For drawing: the held answer, asked for once when there is none.
pub(crate) fn source(path: &Path) -> Source {
    source_of(watch().probe(path, None))
}

/// For starting a game: an answer no older than `asked`.
pub(crate) fn source_since(path: &Path, asked: Instant) -> Source {
    source_of(watch().probe(path, Some(asked)))
}

/// Recheck: ask the storage again at the next look.
pub(crate) fn recheck(path: &Path) {
    watch().forget(path);
}

/// The words for a refusal: the same on every page.
pub(crate) fn refusal_text(result: &ProbeResult) -> (&'static str, &'static str) {
    crate::gui_v2::launch_readiness_summary::source_availability::refusal(result.availability)
}

/// A press waiting for its game's storage to answer.
#[derive(Clone)]
struct Press {
    asked: Instant,
    refused: Option<ProbeResult>,
}

/// Holds a launch button to the storage's answer. `pressed`: the button
/// was pressed this frame. Returns true in the one frame the game may be
/// started: at once for a game on this computer's own disks, otherwise when
/// its storage has answered a check taken at the press. Until then it says
/// Checking beside the button; when the storage does not deliver the file
/// it says so, with a Recheck, and nothing is started.
pub(crate) fn gated_press(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    path: &Path,
    pressed: bool,
) -> bool {
    let id = egui::Id::new(("storage-gated-press", id, path));
    let mut press: Option<Press> = ui.data(|data| data.get_temp(id));
    if pressed {
        press = Some(Press {
            asked: Instant::now(),
            refused: None,
        });
    }
    let Some(mut waiting) = press else {
        return false;
    };
    let mut start = false;
    let mut keep = true;
    if waiting.refused.is_none() {
        match source_since(path, waiting.asked) {
            Source::Open => {
                start = true;
                keep = false;
            }
            Source::Checking => {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.label(CHECKING);
                });
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
            Source::Refused(result) => waiting.refused = Some(result),
        }
    }
    if let Some(result) = &waiting.refused {
        let (headline, explanation) = refusal_text(result);
        crate::ui::components::banner(
            ui,
            headline,
            explanation,
            crate::ui::components::StatusTone::Warning,
        );
        ui.label(result.detail.as_str());
        if ui.button(RECHECK).clicked() {
            recheck(path);
            keep = false;
        }
    }
    ui.data_mut(|data| {
        if keep {
            data.insert_temp(id, waiting);
        } else {
            data.remove::<Press>(id);
        }
    });
    start
}

pub(crate) const CHECKING: &str = "Checking the game's storage";
pub(crate) const RECHECK: &str = "Check storage again";

/// For a page that draws its own notice: `Err` with the sentence to show
/// when a game on `path` must not be started now. Never waits; asks the
/// storage off this thread when it has no answer taken since `asked`.
pub(crate) fn may_start(path: &Path, asked: Instant) -> Result<(), String> {
    match source_since(path, asked) {
        Source::Open => Ok(()),
        Source::Checking => Err(format!("{CHECKING}. Press Play again in a moment.")),
        Source::Refused(result) => {
            let (headline, explanation) = refusal_text(&result);
            Err(format!("{headline}. {explanation}"))
        }
    }
}

/// On a launch's own worker thread, before anything of the game is read:
/// the storage must have answered that it is delivering the file, no
/// longer ago than a Play press accepts. Asked now when it has not (a few
/// seconds at most). Every launch route goes through this, whichever page
/// its button is on.
pub(crate) fn before_launch(path: &Path) -> Result<(), String> {
    let result = watch().probe_waiting(path, FRESH_FOR_LAUNCH);
    if result.availability.playable() {
        return Ok(());
    }
    let (headline, explanation) = refusal_text(&result);
    Err(format!("{headline}. {explanation}"))
}

/// The same, as the error a launch that could not be started reports.
pub(crate) fn before_launch_io(path: &Path) -> std::io::Result<()> {
    before_launch(path).map_err(std::io::Error::other)
}

const FRESH_FOR_LAUNCH: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether the availability says nothing was asked because the budget of
/// readers is spent.
pub(crate) fn budget_spent(result: &ProbeResult) -> bool {
    result.availability == Availability::NotChecked
}
