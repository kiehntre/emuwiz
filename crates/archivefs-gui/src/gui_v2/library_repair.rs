//! Guided repair, in Blue, of a library that EmuWiz will not open because a
//! change to it was cut off (a crash, power loss or forced exit while it was
//! being saved: a SQLite rollback journal with a live header).
//!
//! Core does all of the work and every check: `interrupted_write` tells an
//! interrupted change from a writer still at work, `prepare_journal_recovery`
//! copies the library file and its journal into a new folder and checks a
//! recovered copy, `apply_journal_recovery` lets SQLite roll the journal back
//! on the library itself and proves the result is the checked copy, and
//! `undo_journal_recovery` puts the preserved pair back. This module only
//! decides what to offer, says it in plain words, and runs those calls on a
//! background worker so the window never waits for them.
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use archivefs_core::{InterruptedWrite, JournalRecoveryReceipt, JournalRecoveryState};
use eframe::egui;

use super::{App, pages::primary};

/// Who still has the library open, as far as it could be established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Holder {
    ThisWindow,
    AnotherEmuWiz(u32),
    OtherProgram { pid: u32, name: String },
}

impl Holder {
    fn of(pid: u32) -> Self {
        if pid == std::process::id() {
            Self::ThisWindow
        } else if crate::library_busy::is_another_emuwiz(pid) {
            Self::AnotherEmuWiz(pid)
        } else {
            Self::OtherProgram {
                pid,
                name: crate::library_busy::process_name(pid).unwrap_or_else(|| "unknown".into()),
            }
        }
    }
}

/// What the person is offered for a library that needs recovering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Offer {
    /// A new repair: safety copy, check, roll back.
    Repair,
    /// A repair whose last step was cut off; the same rollback finishes it.
    FinishRepair(PathBuf),
    /// An undo that was cut off; undoing again finishes it.
    FinishUndo(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Checking,
    SafetyCopy,
    Repairing,
    CheckingResult,
    Undoing,
}

impl Step {
    fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking that nothing else is using your library…",
            Self::SafetyCopy => "Making a safety copy of your library and checking it…",
            Self::Repairing => "Undoing the half-finished change…",
            Self::CheckingResult => "Checking your repaired library…",
            Self::Undoing => "Putting your library back as it was before the repair…",
        }
    }
}

/// A repair or undo that stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Failure {
    /// Set when it stopped because something still had the library open.
    pub holder: Option<Holder>,
    /// The library file and journal are exactly as they were.
    pub unchanged: bool,
    /// The recovery folder, once a safety copy exists.
    pub folder: Option<PathBuf>,
    /// What to offer next (a cut-off repair is finished, not restarted).
    pub next: Option<Offer>,
    /// Undo was refused because the library has changed since the repair
    /// (it would drop those changes).
    pub changed_since_repair: bool,
    pub technical: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Repaired {
    pub receipt: Box<JournalRecoveryReceipt>,
    /// Games in the repaired library, when this build could read it.
    pub games: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    /// Nothing to say (the library loaded, or the failure is not ours).
    Idle,
    Checking,
    /// Another EmuWiz or program is still saving to the library.
    StillSaving(Option<Holder>),
    Needed(Offer),
    Confirming(Offer),
    Working(Step),
    Stopped(Failure),
    Repaired(Repaired),
    ConfirmUndo(Repaired),
}

/// What the app must do after a poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Finished {
    /// The library file changed (repaired or undone) or is clear: load it.
    Reload,
}

enum Message {
    Step(Step),
    Checked(Phase),
    Repaired(Result<Option<Repaired>, Failure>),
    Undone(Result<Box<JournalRecoveryReceipt>, Failure>),
}

#[derive(Default)]
pub(super) struct LibraryRepair {
    /// `None` keeps the controller inert (test fixtures, previews): it then
    /// never looks at any library.
    context: Option<egui::Context>,
    /// Tests bind the controller to a disposable library.
    pinned: Option<PathBuf>,
    phase: Option<Phase>,
    /// A sentence shown above the next panel (what an undo did).
    notice: Option<String>,
    job: Option<Receiver<Message>>,
}

impl LibraryRepair {
    pub(super) fn live(context: &egui::Context) -> Self {
        Self {
            context: Some(context.clone()),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn pinned(context: &egui::Context, database: PathBuf) -> Self {
        Self {
            context: Some(context.clone()),
            pinned: Some(database),
            ..Self::default()
        }
    }

    pub(super) fn phase(&self) -> &Phase {
        self.phase.as_ref().unwrap_or(&Phase::Idle)
    }

    pub(super) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// A check, repair or undo is running on the worker. Library loads wait.
    pub(super) fn working(&self) -> bool {
        self.job.is_some()
    }

    fn database(&self) -> Option<PathBuf> {
        if let Some(pinned) = &self.pinned {
            return Some(pinned.clone());
        }
        archivefs_core::default_database_path().ok()
    }

    fn start(&mut self, work: impl FnOnce(&Sender<Message>) + Send + 'static) {
        let Some(context) = self.context.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        crate::gui_v2::backend::spawn_worker(move || {
            work(&tx);
            context.request_repaint();
        });
    }

    /// The library could not be loaded: find out, off the UI thread,
    /// whether an interrupted change is why.
    pub(super) fn library_unavailable(&mut self) {
        if self.context.is_none() || self.working() {
            return;
        }
        if matches!(self.phase(), Phase::Stopped(_) | Phase::Confirming(_)) {
            // Keep what the person is reading; Retry on it checks again.
            return;
        }
        let Some(database) = self.database() else {
            return;
        };
        self.phase = Some(Phase::Checking);
        self.start(move |tx| {
            let _ = tx.send(Message::Checked(check(&database)));
        });
    }

    /// The library loaded: nothing left to repair. A finished repair keeps
    /// its report until it is dismissed.
    pub(super) fn library_loaded(&mut self) {
        if self.working() {
            return;
        }
        if !matches!(self.phase(), Phase::Repaired(_) | Phase::ConfirmUndo(_)) {
            self.phase = None;
            self.notice = None;
        }
    }

    pub(super) fn ask(&mut self) {
        if let Phase::Needed(offer) = self.phase().clone() {
            self.phase = Some(Phase::Confirming(offer));
        }
    }

    pub(super) fn cancel(&mut self) {
        match self.phase().clone() {
            Phase::Confirming(offer) => self.phase = Some(Phase::Needed(offer)),
            Phase::ConfirmUndo(repaired) => self.phase = Some(Phase::Repaired(repaired)),
            _ => {}
        }
    }

    /// Runs the confirmed repair (or finishes a cut-off one).
    pub(super) fn confirm(&mut self) {
        let Phase::Confirming(offer) = self.phase().clone() else {
            return;
        };
        let Some(database) = self.database() else {
            return;
        };
        self.notice = None;
        self.phase = Some(Phase::Working(Step::Checking));
        self.start(move |tx| {
            let report = |step: Step| {
                let _ = tx.send(Message::Step(step));
            };
            let result = match offer {
                Offer::FinishUndo(folder) => {
                    let _ = tx.send(Message::Undone(run_undo(&database, &folder, &report)));
                    return;
                }
                offer => run_repair(&database, &offer, &report),
            };
            let _ = tx.send(Message::Repaired(result));
        });
    }

    pub(super) fn ask_undo(&mut self) {
        if let Phase::Repaired(repaired) = self.phase().clone() {
            self.phase = Some(Phase::ConfirmUndo(repaired));
        }
    }

    pub(super) fn confirm_undo(&mut self) {
        let Phase::ConfirmUndo(repaired) = self.phase().clone() else {
            return;
        };
        let Some(database) = self.database() else {
            return;
        };
        let folder = repaired.receipt.recovery_dir.clone();
        self.phase = Some(Phase::Working(Step::Checking));
        self.start(move |tx| {
            let report = |step: Step| {
                let _ = tx.send(Message::Step(step));
            };
            let _ = tx.send(Message::Undone(run_undo(&database, &folder, &report)));
        });
    }

    /// Retry: forget what was shown. The app loads the library again, and
    /// a load that still fails starts a fresh check.
    pub(super) fn retry(&mut self) {
        if !self.working() {
            self.phase = None;
        }
    }

    pub(super) fn dismiss(&mut self) {
        if !self.working() {
            self.phase = None;
            self.notice = None;
        }
    }

    pub(super) fn poll(&mut self) -> Option<Finished> {
        let mut finished = None;
        while let Some(job) = &self.job {
            let message = match job.try_recv() {
                Ok(message) => message,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    if matches!(self.phase(), Phase::Working(_) | Phase::Checking) {
                        self.phase = Some(Phase::Stopped(Failure {
                            holder: None,
                            unchanged: false,
                            folder: None,
                            next: None,
                            changed_since_repair: false,
                            technical: "The repair worker stopped before reporting.".into(),
                        }));
                    }
                    break;
                }
            };
            match message {
                Message::Step(step) => self.phase = Some(Phase::Working(step)),
                Message::Checked(phase) => {
                    self.job = None;
                    self.phase = Some(phase);
                }
                Message::Repaired(result) => {
                    self.job = None;
                    match result {
                        Ok(Some(repaired)) => {
                            self.phase = Some(Phase::Repaired(repaired));
                            finished = Some(Finished::Reload);
                        }
                        Ok(None) => {
                            self.phase = None;
                            finished = Some(Finished::Reload);
                        }
                        Err(failure) => self.phase = Some(Phase::Stopped(failure)),
                    }
                }
                Message::Undone(result) => {
                    self.job = None;
                    match result {
                        Ok(receipt) => {
                            self.notice = Some(undone_notice(&receipt));
                            self.phase = None;
                            finished = Some(Finished::Reload);
                        }
                        Err(failure) => self.phase = Some(Phase::Stopped(failure)),
                    }
                }
            }
        }
        finished
    }

    /// Whether this controller's panel replaces the plain load-failure one.
    /// A writer still at work is the load-failure panel's own case (#770's
    /// "Another EmuWiz is still updating your library"), so it keeps it.
    pub(super) fn takes_over_failure(&self) -> bool {
        !matches!(self.phase(), Phase::Idle | Phase::StillSaving(_))
    }
}

/// The most recent recovery of this library, when it was cut off.
fn unfinished(database: &Path) -> Option<Offer> {
    let latest = archivefs_core::journal_recoveries(database).pop()?;
    match latest.state {
        JournalRecoveryState::Applying => Some(Offer::FinishRepair(latest.recovery_dir)),
        JournalRecoveryState::Undoing => Some(Offer::FinishUndo(latest.recovery_dir)),
        _ => None,
    }
}

/// Reads only the journal's header, the lock table and recovery receipts.
fn check(database: &Path) -> Phase {
    match archivefs_core::interrupted_write(database) {
        Ok(InterruptedWrite::NeedsRecovery) => {
            Phase::Needed(unfinished(database).unwrap_or(Offer::Repair))
        }
        Ok(InterruptedWrite::WriterActive) => {
            Phase::StillSaving(crate::library_busy::write_lock_holder(database).map(Holder::of))
        }
        // Not ours: the plain load-failure panel speaks.
        Ok(InterruptedWrite::None) | Err(_) => Phase::Idle,
    }
}

/// Refuses, before anything is created, while anything has the library open.
fn require_nobody_holds(database: &Path) -> Result<(), Failure> {
    let stopped = |holder, technical| Failure {
        holder,
        unchanged: true,
        folder: None,
        next: None,
        changed_since_repair: false,
        technical,
    };
    match archivefs_core::interrupted_write(database) {
        Ok(InterruptedWrite::WriterActive) => {
            let holder = crate::library_busy::write_lock_holder(database).map(Holder::of);
            return Err(stopped(
                holder.or(Some(Holder::OtherProgram {
                    pid: 0,
                    name: "unknown".into(),
                })),
                "A SQLite write lock is held on the library database.".into(),
            ));
        }
        Err(error) => return Err(stopped(None, error.to_string())),
        Ok(_) => {}
    }
    match archivefs_core::library_database_open_by(database) {
        Ok(holders) if holders.is_empty() => Ok(()),
        Ok(holders) => Err(stopped(
            Some(Holder::of(holders[0])),
            format!(
                "The library database or its journal is open in process {}.",
                holders
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
        Err(error) => Err(stopped(None, error.to_string())),
    }
}

/// The whole guided repair, on the worker. `Ok(None)`: nothing needed
/// repairing any more.
pub(super) fn run_repair(
    database: &Path,
    offer: &Offer,
    report: &dyn Fn(Step),
) -> Result<Option<Repaired>, Failure> {
    report(Step::Checking);
    if matches!(offer, Offer::Repair)
        && matches!(
            archivefs_core::interrupted_write(database),
            Ok(InterruptedWrite::None)
        )
    {
        return Ok(None);
    }
    require_nobody_holds(database)?;
    report(Step::SafetyCopy);
    let folder = match offer {
        Offer::FinishRepair(folder) => folder.clone(),
        _ => {
            archivefs_core::prepare_journal_recovery(database)
                .map_err(|error| Failure {
                    holder: None,
                    unchanged: true,
                    folder: None,
                    next: None,
                    changed_since_repair: false,
                    technical: error.to_string(),
                })?
                .recovery_dir
        }
    };
    report(Step::Repairing);
    let receipt = archivefs_core::apply_journal_recovery(database, &folder).map_err(|error| {
        // Whether SQLite had started on the library is read off the receipt.
        let cut_off = archivefs_core::read_journal_recovery_receipt(&folder)
            .is_ok_and(|receipt| receipt.state == JournalRecoveryState::Applying);
        Failure {
            holder: None,
            unchanged: !cut_off,
            folder: Some(folder.clone()),
            next: Some(if cut_off {
                Offer::FinishRepair(folder.clone())
            } else {
                Offer::Repair
            }),
            changed_since_repair: false,
            technical: error.to_string(),
        }
    })?;
    report(Step::CheckingResult);
    let games = archivefs_core::Database::open_read_only(database)
        .and_then(|db| db.load_archives())
        .map(|archives| archives.len())
        .ok();
    Ok(Some(Repaired {
        receipt: Box::new(receipt),
        games,
    }))
}

/// Undo of an applied repair, on the worker.
pub(super) fn run_undo(
    database: &Path,
    folder: &Path,
    report: &dyn Fn(Step),
) -> Result<Box<JournalRecoveryReceipt>, Failure> {
    report(Step::Checking);
    match archivefs_core::library_database_open_by(database) {
        Ok(holders) if !holders.is_empty() => {
            return Err(Failure {
                holder: Some(Holder::of(holders[0])),
                unchanged: true,
                folder: Some(folder.to_path_buf()),
                next: None,
                changed_since_repair: false,
                technical: format!("The library database is open in process {}.", holders[0]),
            });
        }
        _ => {}
    }
    // Undo would put back the library as it was before the repair and
    // silently drop anything saved since: refuse that, plainly.
    if let Ok(receipt) = archivefs_core::read_journal_recovery_receipt(folder)
        && receipt.state == JournalRecoveryState::Applied
        && archivefs_core::changed_since_journal_recovery(database, &receipt).unwrap_or(false)
    {
        return Err(Failure {
            holder: None,
            unchanged: true,
            folder: Some(folder.to_path_buf()),
            next: None,
            changed_since_repair: true,
            technical: archivefs_core::UNDO_REFUSED_CHANGED_SINCE_REPAIR.into(),
        });
    }
    report(Step::Undoing);
    archivefs_core::undo_journal_recovery(database, folder)
        .map(Box::new)
        .map_err(|error| {
            let state = archivefs_core::read_journal_recovery_receipt(folder)
                .map(|receipt| receipt.state)
                .ok();
            Failure {
                holder: None,
                unchanged: state == Some(JournalRecoveryState::Applied),
                folder: Some(folder.to_path_buf()),
                next: (state == Some(JournalRecoveryState::Undoing))
                    .then(|| Offer::FinishUndo(folder.to_path_buf())),
                changed_since_repair: error
                    .to_string()
                    .contains(archivefs_core::UNDO_REFUSED_CHANGED_SINCE_REPAIR),
                technical: error.to_string(),
            }
        })
}

// ---- Words -----------------------------------------------------------------

pub(super) const NEEDED_HEADING: &str = "Your library needs a quick repair";
pub(super) const NEEDED: &str = "EmuWiz was closed while it was saving a change to your library, so the change was left half-finished and EmuWiz cannot open your library until it is repaired. The repair undoes that half-finished change, which puts your library back exactly as it was last saved. Your game files are not touched.";
pub(super) const SAFETY_FIRST: &str = "Before anything is changed, EmuWiz makes a safety copy of your library and checks it. The copy is kept.";
pub(super) const REPAIR: &str = "Repair my library";
pub(super) const FINISH_REPAIR_HEADING: &str = "Your library repair was interrupted";
pub(super) const FINISH_REPAIR: &str = "A repair of your library started but did not finish. Finishing it completes the same repair from the safety copy that was already made and checked. Your game files are not touched.";
pub(super) const FINISH_REPAIR_ACTION: &str = "Finish the repair";
pub(super) const FINISH_UNDO_HEADING: &str = "Undoing the repair was interrupted";
pub(super) const FINISH_UNDO: &str = "EmuWiz was putting your library back as it was before a repair, and that did not finish. Finishing it completes the undo from the safety copy. Your library as it was after the repair is kept too.";
pub(super) const FINISH_UNDO_ACTION: &str = "Finish undoing";
pub(super) const CONFIRM_HEADING: &str = "Repair your library?";
pub(super) const CONFIRM: &str = "EmuWiz will:\n1. make a safety copy of your library and check it,\n2. undo the half-finished change,\n3. check your repaired library.\nThe half-finished change is not kept. If EmuWiz was scanning your game folders when it closed, scan again afterwards to pick up what that scan had not saved. Close any other EmuWiz windows first.";
pub(super) const CONFIRM_ACTION: &str = "Repair";
pub(super) const CHECKING: &str = "Checking your library…";
pub(super) const WORKING_HEADING: &str = "Repairing your library";
pub(super) const WORKING_NOTE: &str =
    "You can keep using EmuWiz while this runs. Please do not close it.";
pub(super) const UNDO_WORKING_HEADING: &str = "Undoing the repair";
pub(super) const REPAIRED_HEADING: &str = "Your library has been repaired";
pub(super) const UNDO: &str = "Undo repair";
pub(super) const DONE: &str = "Done";
pub(super) const CONFIRM_UNDO_HEADING: &str = "Undo the repair?";
pub(super) const CONFIRM_UNDO: &str = "This puts your library back exactly as it was before the repair, including the half-finished change, so EmuWiz cannot open it again until it is repaired. Your library as it is now is saved in the repair folder first.";
pub(super) const STOPPED_HEADING: &str = "The repair could not be finished";
pub(super) const UNDO_REFUSED_HEADING: &str = "Undo was not done";
pub(super) const UNDO_REFUSED: &str = "Your library has changed since the repair, so Undo would lose those changes. Nothing was changed: your library is exactly as it is now, and the safety copy is still kept.";
pub(super) const HELD_HEADING: &str = "Your library is in use";
pub(super) const MANUAL: &str = "If this keeps happening, the manual recovery steps are in the EmuWiz documentation (DATABASE_RECOVERY.md).";

fn holder_sentence(holder: &Holder) -> String {
    match holder {
        Holder::ThisWindow => "This EmuWiz window is still finishing something with your library. Wait a moment, then try again.".into(),
        Holder::AnotherEmuWiz(pid) => format!(
            "Another EmuWiz on this computer (process {pid}) still has your library open, so EmuWiz cannot safely change it now. Close that EmuWiz, or wait for it to finish, then try again."
        ),
        Holder::OtherProgram { pid: 0, .. } => "Something on this computer is still saving to your library, so EmuWiz cannot safely change it now. Close any other EmuWiz windows, wait a moment, then try again.".into(),
        Holder::OtherProgram { pid, name } => format!(
            "Another program on this computer ({name}, process {pid}) has your library file open, so EmuWiz cannot safely change it now. Close it, then try again."
        ),
    }
}

/// Heading and plain text for a phase. `None` for phases with no panel.
pub(super) fn words(phase: &Phase) -> Option<(&'static str, String)> {
    Some(match phase {
        Phase::Idle => return None,
        Phase::Checking => (CHECKING, String::new()),
        // The load-failure panel's own words (#770) cover a writer at work.
        Phase::StillSaving(_) => return None,
        Phase::Needed(Offer::Repair) | Phase::Confirming(Offer::Repair) => {
            (NEEDED_HEADING, format!("{NEEDED}\n\n{SAFETY_FIRST}"))
        }
        Phase::Needed(Offer::FinishRepair(_)) | Phase::Confirming(Offer::FinishRepair(_)) => {
            (FINISH_REPAIR_HEADING, FINISH_REPAIR.into())
        }
        Phase::Needed(Offer::FinishUndo(_)) | Phase::Confirming(Offer::FinishUndo(_)) => {
            (FINISH_UNDO_HEADING, FINISH_UNDO.into())
        }
        Phase::Working(Step::Undoing) => (UNDO_WORKING_HEADING, WORKING_NOTE.into()),
        Phase::Working(_) => (WORKING_HEADING, WORKING_NOTE.into()),
        Phase::Stopped(failure) => match &failure.holder {
            Some(holder) => (
                HELD_HEADING,
                format!("{} Nothing was changed.", holder_sentence(holder)),
            ),
            None if failure.changed_since_repair => (UNDO_REFUSED_HEADING, UNDO_REFUSED.into()),
            None => (STOPPED_HEADING, stopped_text(failure)),
        },
        Phase::Repaired(repaired) | Phase::ConfirmUndo(repaired) => {
            (REPAIRED_HEADING, repaired_text(repaired))
        }
    })
}

fn stopped_text(failure: &Failure) -> String {
    let mut text = String::from(if failure.unchanged {
        "EmuWiz stopped before changing anything: your library is exactly as it was."
    } else if matches!(failure.next, Some(Offer::FinishUndo(_))) {
        "Undoing the repair stopped part-way. Press Try again to finish it."
    } else if matches!(failure.next, Some(Offer::FinishRepair(_))) {
        "The repair stopped part-way. Press Try again to finish it; it continues from the same checked safety copy."
    } else {
        "EmuWiz could not tell how far it got."
    });
    if let Some(folder) = &failure.folder {
        text.push_str(&format!(
            " The safety copy is untouched in {}.",
            folder.display()
        ));
    }
    text.push(' ');
    text.push_str(MANUAL);
    text
}

fn repaired_text(repaired: &Repaired) -> String {
    let receipt = &repaired.receipt;
    let mut text = match repaired.games {
        Some(1) => "Your library opens again with 1 game, and it passed its integrity check.".to_string(),
        Some(games) => format!(
            "Your library opens again with {games} games, and it passed its integrity check."
        ),
        None if !receipt.opens_as_current_library => "Your library is whole again and passed its integrity check. It was saved by an older EmuWiz, so it now needs the usual library upgrade.".to_string(),
        None => "Your library is whole again and passed its integrity check.".to_string(),
    };
    text.push(' ');
    text.push_str(if receipt.journal_restored_content {
        "The half-finished change was undone, so anything it had not finished saving is not in your library. If EmuWiz was scanning when it closed, scan your game folders again."
    } else {
        "Nothing had to be undone: the half-finished change had not reached your library yet."
    });
    text.push_str(&format!(
        "\n\nA safety copy of your library as it was before the repair is kept in {}. EmuWiz never deletes it; you can delete it yourself when you no longer need it.",
        receipt.recovery_dir.display()
    ));
    text
}

fn undone_notice(receipt: &JournalRecoveryReceipt) -> String {
    let kept = receipt
        .undo
        .as_ref()
        .map(|undo| undo.set_aside_dir.display().to_string())
        .unwrap_or_else(|| receipt.recovery_dir.display().to_string());
    format!(
        "The repair was undone: your library is back exactly as it was before the repair. Your library as it was after the repair is kept in {kept}."
    )
}

fn technical_of(phase: &Phase) -> Option<String> {
    match phase {
        Phase::Stopped(failure) => Some(failure.technical.clone()),
        Phase::Repaired(repaired) | Phase::ConfirmUndo(repaired) => {
            let receipt = &repaired.receipt;
            Some(format!(
                "Library database: {}\nRecovery folder: {}\nOriginal database SHA-256 {} ({} bytes), journal {} bytes\nRepaired database SHA-256 {}\nSchema {}",
                receipt.database_path.display(),
                receipt.recovery_dir.display(),
                receipt.database.sha256,
                receipt.database.bytes,
                receipt.journal.bytes,
                receipt.recovered.sha256,
                receipt.schema_version
            ))
        }
        _ => None,
    }
}

// ---- Panel -----------------------------------------------------------------

/// The one button on a stopped card. A refused Undo (the library changed
/// since the repair) is not retried: trying again would be refused again,
/// so it closes the card and the library stays as it is.
fn stopped_action(failure: &Failure) -> (&'static str, Choice) {
    if failure.changed_since_repair {
        (DONE, Choice::Dismiss)
    } else {
        ("Try again", Choice::Retry)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Ask,
    Confirm,
    Cancel,
    Retry,
    AskUndo,
    ConfirmUndo,
    Dismiss,
}

impl App {
    pub(super) fn poll_library_repair(&mut self) {
        if self.library_repair.poll() == Some(Finished::Reload) {
            self.retry_library_load();
        }
    }

    /// The repair panel. Drawn in place of the load-failure panel while a
    /// repair is offered or running, and above the page to report one.
    pub(super) fn show_library_repair(&mut self, ui: &mut egui::Ui) {
        let phase = self.library_repair.phase().clone();
        let Some((heading, text)) = words(&phase) else {
            return;
        };
        let notice = self.library_repair.notice().map(str::to_string);
        let mut choice = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            if let Some(notice) = &notice {
                ui.label(notice);
                ui.add_space(6.0);
            }
            match &phase {
                Phase::Checking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(heading);
                    });
                    return;
                }
                Phase::Working(step) => {
                    ui.heading(heading);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(step.label());
                    });
                    ui.label(&text);
                    return;
                }
                _ => {}
            }
            ui.heading(heading);
            ui.label(&text);
            match &phase {
                Phase::Confirming(_) => {
                    ui.add_space(6.0);
                    ui.strong(CONFIRM_HEADING);
                    ui.label(CONFIRM);
                }
                Phase::ConfirmUndo(_) => {
                    ui.add_space(6.0);
                    ui.strong(CONFIRM_UNDO_HEADING);
                    ui.label(CONFIRM_UNDO);
                }
                _ => {}
            }
            ui.horizontal_wrapped(|ui| match &phase {
                Phase::Needed(offer) => {
                    let label = match offer {
                        Offer::Repair => REPAIR,
                        Offer::FinishRepair(_) => FINISH_REPAIR_ACTION,
                        Offer::FinishUndo(_) => FINISH_UNDO_ACTION,
                    };
                    if primary(ui, label) {
                        choice = Some(Choice::Ask);
                    }
                    if ui.button("Retry").clicked() {
                        choice = Some(Choice::Retry);
                    }
                }
                Phase::Confirming(offer) => {
                    let label = match offer {
                        Offer::Repair => CONFIRM_ACTION,
                        Offer::FinishRepair(_) => FINISH_REPAIR_ACTION,
                        Offer::FinishUndo(_) => FINISH_UNDO_ACTION,
                    };
                    if primary(ui, label) {
                        choice = Some(Choice::Confirm);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(Choice::Cancel);
                    }
                }
                Phase::Stopped(failure) => {
                    let (label, chosen) = stopped_action(failure);
                    if primary(ui, label) {
                        choice = Some(chosen);
                    }
                }
                Phase::Repaired(_) => {
                    if primary(ui, DONE) {
                        choice = Some(Choice::Dismiss);
                    }
                    if ui.button(UNDO).clicked() {
                        choice = Some(Choice::AskUndo);
                    }
                }
                Phase::ConfirmUndo(_) => {
                    if primary(ui, UNDO) {
                        choice = Some(Choice::ConfirmUndo);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(Choice::Cancel);
                    }
                }
                Phase::Idle | Phase::StillSaving(_) | Phase::Checking | Phase::Working(_) => {}
            });
            if let Some(technical) = technical_of(&phase) {
                egui::CollapsingHeader::new("Technical details")
                    .id_salt("library_repair_details")
                    .show(ui, |ui| {
                        ui.label(technical);
                    });
            }
        });
        match choice {
            Some(Choice::Ask) => self.library_repair.ask(),
            Some(Choice::Confirm) => self.library_repair.confirm(),
            Some(Choice::Cancel) => self.library_repair.cancel(),
            Some(Choice::Retry) => {
                // A library that has become readable simply loads.
                self.library_repair.retry();
                self.retry_library_load();
            }
            Some(Choice::AskUndo) => self.library_repair.ask_undo(),
            Some(Choice::ConfirmUndo) => self.library_repair.confirm_undo(),
            Some(Choice::Dismiss) => self.library_repair.dismiss(),
            None => {}
        }
    }
}

#[cfg(test)]
#[path = "library_repair_tests.rs"]
mod tests;
