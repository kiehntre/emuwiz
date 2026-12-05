//! PS3 package games on the launch page: one status, and Install Game through
//! RPCS3's own installer.
//!
//! EmuWiz never unpacks a package and never writes into the RPCS3 profile.
//! "Install now" starts `rpcs3 --installpkg <file>`; RPCS3 asks the player to
//! confirm and reports no progress, so the row shows the state only and the
//! result is read back from the profile when RPCS3 closes.
//!
//! Nothing here opens the package or the profile on the interface thread:
//! every check (the package header, the licence folders, RPCS3's profile,
//! free space) runs on one worker thread at a time, and its answer is used
//! only if the same package is still shown. A package on storage that is
//! not on this computer's own disks is first asked for through the shared
//! bounded reader ([`archivefs_core::source_availability`]); when that
//! storage is not delivering, the package is not opened at all.

use std::path::{Path, PathBuf};

use archivefs_core::launch::process_spawn::{WatchedProcess, spawn_watched_process};
use archivefs_core::launch::rpcs3_packages::{
    Ps3InstallPreview, Ps3PackageStatus, installed_ps3_title_play_command, ps3_package_status,
    rpcs3_install_package_command, wording,
};
use archivefs_core::patch_manager::{
    Rpcs3LaunchBinding, Rpcs3ProfileDiscoveryRoots, discover_rpcs3_profiles,
    resolve_rpcs3_native_launch_binding,
};
use archivefs_core::ps3_packages::PackageFact;
use archivefs_core::source_availability::ProbeResult;
use eframe::egui;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use std::time::{Duration, Instant};

/// Shown while a check is out.
const CHECKING_PACKAGE: &str = "Checking this package…";
/// The package's storage is not delivering, or the check did not come back.
const STORAGE_NOT_RESPONDING: &str = "This package could not be opened because the drive or \
     folder it is on is not responding. Nothing was changed.";
const CHECK_FAILED: &str = "EmuWiz could not check this package. Nothing was changed.";
const NOTHING_CHANGED: &str = "Nothing was changed.";
/// Heads the technical reason, on a line of its own under the sentence.
const DETAILS: &str = "Details";
/// How long the panel waits for a check: the shared reader's probe deadline
/// and grace (4.5 s) and its longest bounded read (20 s), with a little room.
const PATIENCE: Duration = Duration::from_secs(25);

pub(crate) fn is_package(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pkg"))
}

/// The RPCS3 the package would be installed with.
struct Emulator {
    binding: Rpcs3LaunchBinding,
    dev_hdd0: PathBuf,
}

fn find_emulator() -> Result<Emulator, String> {
    let roots = Rpcs3ProfileDiscoveryRoots::from_environment()
        .map_err(|_| "RPCS3 could not be looked for: the home folder is not known.".to_string())?;
    discover_rpcs3_profiles(&roots)
        .profiles
        .into_iter()
        .filter(|profile| profile.eligible)
        .find_map(|profile| {
            resolve_rpcs3_native_launch_binding(&profile)
                .ok()
                .map(|binding| Emulator {
                    binding,
                    dev_hdd0: profile.dev_hdd0_path.clone(),
                })
        })
        .ok_or_else(|| "RPCS3 was not found. Set it up in Emulator Setup first.".to_string())
}

/// The package as it is on disk: a row reached through a library link is
/// read through the shared link gate, and RPCS3 is given the real file.
fn observe(row: &Path) -> Result<(PackageFact, PathBuf), String> {
    use archivefs_core::launch::linked_content;
    let real = match linked_content::linked_real_file(row) {
        Some(real) => real?,
        None => row.to_path_buf(),
    };
    // Licence files are looked for beside the package and in an `exdata`
    // folder beside it or one level up; they are never opened.
    let licence_folders: Vec<PathBuf> = real
        .ancestors()
        .skip(1)
        .take(2)
        .map(|folder| folder.join("exdata"))
        .collect();
    let trusted = archivefs_core::safe_read::TrustedRoots::from_paths(real.parent());
    let fact = archivefs_core::ps3_packages::observe_package(&real, &trusted, &licence_folders)?;
    Ok((fact, real))
}

/// What a PS4 package row is told instead of the PS3 panel.
pub(crate) const PS4_PACKAGE_SENTENCE: &str = "shadPS4 plays extracted PS4 games. This is a \
     package file; EmuWiz does not install PS4 packages yet.";

/// A PS4 package starts with `\x7FCNT`; a PS3 or Vita one with `\x7FPKG`.
fn is_ps4_package_header(header: &[u8]) -> bool {
    header.starts_with(b"\x7FCNT")
}

/// Reads four bytes of the row's real file (through the shared link check).
fn row_is_ps4_package(row: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 4];
    archivefs_core::launch::linked_content::open_content_file(row)
        .is_ok_and(|(mut file, _)| file.read_exact(&mut header).is_ok())
        && is_ps4_package_header(&header)
}

struct Checked {
    /// The row is a PS4 package: the PS3 panel does not apply to it.
    ps4: bool,
    fact: Result<(PackageFact, PathBuf), String>,
    emulator: Result<Emulator, String>,
    status: Ps3PackageStatus,
    /// Space and install folder, measured with the check when the package
    /// can be installed.
    preview: Option<Ps3InstallPreview>,
    /// The package was not opened: the panel's own plain sentence and the
    /// technical reason shown under "Details", instead of the status line.
    refusal: Option<(String, Option<String>)>,
}

impl Checked {
    fn refused(sentence: impl Into<String>, detail: Option<String>) -> Self {
        let sentence = sentence.into();
        Self {
            ps4: false,
            fact: Err(sentence.clone()),
            emulator: Err(sentence.clone()),
            status: Ps3PackageStatus::CouldNotBeChecked(sentence.clone()),
            preview: None,
            refusal: Some((sentence, detail)),
        }
    }
}

/// Asks the shared bounded reader whether a file's storage is delivering.
type Probe = dyn Fn(&Path) -> ProbeResult + Send + Sync;

/// Everything the panel needs to know about a row. Runs on the worker
/// thread only. With a `probe`, a package whose storage is not delivering
/// is refused before anything of it is opened here.
fn check(row: &Path, probe: Option<&Probe>) -> Checked {
    if let Some(probe) = probe {
        let answer = probe(row);
        if !answer.availability.playable() {
            return Checked::refused(STORAGE_NOT_RESPONDING, Some(answer.detail));
        }
    }
    // Storage that answers: a dead link, a refused file or a link loop is
    // said in the same plain words as on the readiness card.
    if let Some(reason) = crate::selected_evidence_page::plain_refusal(row) {
        return Checked::refused(format!("{reason} {NOTHING_CHANGED}"), None);
    }
    let fact = observe(row);
    let emulator = find_emulator();
    let status = match (&fact, &emulator) {
        (Err(reason), _) => Ps3PackageStatus::CouldNotBeChecked(reason.clone()),
        (Ok(_), Err(reason)) => Ps3PackageStatus::CouldNotBeChecked(reason.clone()),
        (Ok((fact, _)), Ok(emulator)) => ps3_package_status(&Ok(fact.clone()), &emulator.dev_hdd0),
    };
    let preview = match (&fact, &emulator) {
        (Ok((fact, _)), Ok(emulator)) if status.can_install() => {
            Some(Ps3InstallPreview::measure(&emulator.dev_hdd0, fact))
        }
        _ => None,
    };
    Checked {
        ps4: fact.is_err() && row_is_ps4_package(row),
        fact,
        emulator,
        status,
        preview,
        refusal: None,
    }
}

type Checker = Arc<dyn Fn(&Path) -> Checked + Send + Sync>;

/// The real check. In unit tests the shared reader is not started (it runs
/// this executable again); tests of the gate hand `check` a stand-in.
fn live_checker() -> Checker {
    #[cfg(not(test))]
    let checker: Checker = {
        let prober = archivefs_core::source_availability::SourceProber::live();
        Arc::new(move |row: &Path| check(row, Some(&|path: &Path| prober.probe(path))))
    };
    #[cfg(test)]
    let checker: Checker = Arc::new(|row: &Path| check(row, None));
    checker
}

/// What the answer of a check is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Then {
    /// Only shown.
    #[default]
    Show,
    /// RPCS3's installer closed: say whether the game is installed now.
    InstallResult,
    /// "Install now" was pressed: start RPCS3's installer if all still holds.
    StartInstall,
    /// Play was pressed: start the installed game if all still holds.
    Play,
}

#[derive(Default)]
enum Flow {
    #[default]
    Idle,
    Preview(Ps3InstallPreview),
    /// Shown while everything is checked again before RPCS3 is started;
    /// Cancel still works here.
    Starting,
    Open(Box<WatchedProcess>),
    /// Shown while the profile is read again.
    Checking,
    Result(String),
}

pub(crate) struct Controller {
    path: Option<PathBuf>,
    checked: Option<Checked>,
    flow: Flow,
    /// RPCS3 started by Play for the installed game; only watched.
    playing: Option<Box<WatchedProcess>>,
    /// Goes up with every question; an answer to an older one is dropped.
    generation: u64,
    /// The current question has no answer yet.
    waiting: bool,
    /// When the current question was asked; it is given up after `patience`.
    asked: Instant,
    patience: Duration,
    /// What the current question's answer is for.
    then: Then,
    /// The generation the one worker is out for.
    in_flight: Option<u64>,
    /// The current question waits for the worker that is out for another.
    queued: bool,
    checker: Checker,
    tx: Sender<(u64, Option<Checked>)>,
    rx: Receiver<(u64, Option<Checked>)>,
}

impl Default for Controller {
    fn default() -> Self {
        Self::with_checker(live_checker())
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
}

impl Controller {
    fn with_checker(checker: Checker) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            path: None,
            checked: None,
            flow: Flow::Idle,
            playing: None,
            generation: 0,
            waiting: false,
            asked: Instant::now(),
            patience: PATIENCE,
            then: Then::Show,
            in_flight: None,
            queued: false,
            checker,
            tx,
            rx,
        }
    }

    /// Asks for the shown package to be checked. Never blocks: the check
    /// runs on the worker, and `then` is acted on when its answer is read.
    fn ask(&mut self, then: Then, repaint: &egui::Context) {
        self.generation += 1;
        self.then = then;
        self.waiting = true;
        self.asked = Instant::now();
        self.send_worker(repaint);
    }

    fn send_worker(&mut self, repaint: &egui::Context) {
        let Some(path) = self.path.clone() else {
            self.waiting = false;
            return;
        };
        if self.in_flight.is_some() {
            // One check out at a time: this one starts when that is back.
            self.queued = true;
            return;
        }
        let (generation, tx, checker, repaint) = (
            self.generation,
            self.tx.clone(),
            Arc::clone(&self.checker),
            repaint.clone(),
        );
        let spawned = std::thread::Builder::new()
            .name("ps3-package-check".into())
            .spawn(move || {
                // Always answers, so a failed check never keeps the slot.
                let checked =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| checker(&path))).ok();
                let _ = tx.send((generation, checked));
                repaint.request_repaint();
            });
        if spawned.is_ok() {
            self.in_flight = Some(generation);
        } else {
            self.waiting = false;
            self.checked = Some(Checked::refused(
                CHECK_FAILED,
                Some("The check could not be started.".into()),
            ));
        }
    }

    /// DISPLAY STATE ONLY, kept until the dependency below lands; do not
    /// grow it. It reads nothing, stops nothing and retries nothing.
    /// Dependency (owner instruction 16, 2026-12-05; AUTODAT's follow-up
    /// after the stalled-storage PR): the package header read moves into
    /// the shared killable reader (`source_availability`), whose own
    /// deadline then answers a stalled read. Remove this give-up and
    /// `PATIENCE` when that is in.
    ///
    /// A check that has not come back within `patience` is given up: the
    /// panel says the storage is not responding and offers Check again.
    /// Its worker cannot be stopped (it is inside a read); it stays the one
    /// worker out, so no other is started until it ends, and whatever it
    /// answers then is dropped. Nothing waiting on the check is started.
    fn give_up_if_overdue(&mut self, repaint: &egui::Context) {
        if !self.waiting {
            return;
        }
        let waited = self.asked.elapsed();
        if waited < self.patience {
            repaint.request_repaint_after(self.patience - waited);
            return;
        }
        self.generation += 1;
        self.waiting = false;
        self.queued = false;
        self.then = Then::Show;
        self.flow = Flow::Idle;
        self.checked = Some(Checked::refused(
            STORAGE_NOT_RESPONDING,
            Some(format!(
                "The check did not come back within {} seconds.",
                self.patience.as_secs()
            )),
        ));
    }

    /// Takes in what came back. `Some` when the current question was
    /// answered: what that answer is for.
    fn take_answers(&mut self, repaint: &egui::Context) -> Option<Then> {
        let mut answered = None;
        while let Ok((generation, checked)) = self.rx.try_recv() {
            if self.in_flight == Some(generation) {
                self.in_flight = None;
            }
            if generation == self.generation && self.waiting {
                self.checked = Some(checked.unwrap_or_else(|| {
                    Checked::refused(CHECK_FAILED, Some("The check stopped unexpectedly.".into()))
                }));
                self.waiting = false;
                answered = Some(std::mem::take(&mut self.then));
            }
        }
        if self.in_flight.is_none() && std::mem::take(&mut self.queued) && self.waiting {
            self.send_worker(repaint);
        }
        answered
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, path: Option<&Path>) {
        let path = path.filter(|path| is_package(path));
        let repaint = ui.ctx().clone();
        if self.path.as_deref() != path {
            // RPCS3, if open for another package, is left alone: only the
            // watch on it ends. An answer still on its way is dropped.
            self.path = path.map(Path::to_path_buf);
            self.flow = Flow::Idle;
            self.checked = None;
            self.generation += 1;
            self.waiting = false;
            self.queued = false;
            if self.path.is_some() {
                self.ask(Then::Show, &repaint);
            }
        }
        let answered = self.take_answers(&repaint);
        if self.path.is_none() {
            return;
        }
        self.give_up_if_overdue(&repaint);
        match answered {
            Some(Then::InstallResult) => {
                let installed = self
                    .checked
                    .as_ref()
                    .is_some_and(|checked| checked.status == Ps3PackageStatus::Installed);
                self.flow = Flow::Result(
                    if installed {
                        wording::RESULT_INSTALLED
                    } else {
                        wording::RESULT_NOT_INSTALLED
                    }
                    .into(),
                );
            }
            // Cancel pressed meanwhile leaves the flow elsewhere: not started.
            Some(Then::StartInstall) if matches!(self.flow, Flow::Starting) => {
                self.flow = self.start();
            }
            Some(Then::Play) => match self.play() {
                Ok(process) => self.playing = Some(Box::new(process)),
                Err(reason) => {
                    self.flow =
                        Flow::Result(format!("{}{reason}", wording::RESULT_COULD_NOT_START));
                }
            },
            _ => {}
        }
        if let Flow::Open(process) = &mut self.flow {
            if process.poll().is_some() {
                self.flow = Flow::Checking;
                self.ask(Then::InstallResult, &repaint);
            } else {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
        let waiting = self.waiting;
        let Some(checked) = &self.checked else {
            if waiting {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(CHECKING_PACKAGE);
                });
            }
            return;
        };
        if checked.ps4 {
            ui.label(PS4_PACKAGE_SENTENCE);
            return;
        }
        let mut next: Option<Flow> = None;
        let mut again = false;
        let mut play = false;
        if self
            .playing
            .as_mut()
            .is_some_and(|process| process.poll().is_some())
        {
            self.playing = None;
        }
        let playing = self.playing.is_some();
        ui.group(|ui| {
            ui.strong("PS3 package game");
            let badge = egui::RichText::new(checked.status.badge()).strong();
            ui.label(
                if matches!(checked.status, Ps3PackageStatus::Incomplete(_)) {
                    badge.color(ui.visuals().warn_fg_color)
                } else {
                    badge
                },
            );
            match &checked.refusal {
                Some((sentence, detail)) => {
                    ui.label(sentence);
                    if let Some(detail) = detail {
                        ui.small(DETAILS);
                        ui.small(detail);
                    }
                }
                None => {
                    ui.label(checked.status.sentence());
                }
            }
            if let Ps3PackageStatus::Incomplete(missing) = &checked.status {
                for item in missing {
                    ui.label(item);
                }
                ui.label(wording::INCOMPLETE_REMEDY);
            }
            match &self.flow {
                Flow::Idle | Flow::Result(_) if waiting => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(CHECKING_PACKAGE);
                    });
                }
                Flow::Idle | Flow::Result(_) => {
                    if let Flow::Result(line) = &self.flow {
                        ui.label(line);
                    }
                    ui.horizontal(|ui| {
                        if checked.status == Ps3PackageStatus::Installed
                            && ui
                                .add_enabled(!playing, egui::Button::new("Play"))
                                .clicked()
                        {
                            play = true;
                        }
                        if checked.status.can_install()
                            && let Some(preview) = &checked.preview
                            && ui.button(wording::INSTALL_GAME).clicked()
                        {
                            next = Some(Flow::Preview(preview.clone()));
                        }
                        if ui.button(wording::CHECK_AGAIN).clicked() {
                            again = true;
                        }
                    });
                }
                Flow::Preview(preview) => {
                    ui.separator();
                    ui.strong(wording::PREVIEW_HEADING);
                    ui.label(format!(
                        "Installs into: {}",
                        preview.install_folder.display()
                    ));
                    if let Ok((fact, real)) = &checked.fact {
                        ui.label(format!(
                            "Adds: the game from {} ({}).",
                            real.display(),
                            fact.content_id
                        ));
                    }
                    ui.label(match preview.free_bytes {
                        Some(free) => format!(
                            "Space needed: about {}. Free: {}.",
                            megabytes(preview.needed_bytes),
                            megabytes(free)
                        ),
                        None => format!(
                            "Space needed: about {}. Free space could not be measured.",
                            megabytes(preview.needed_bytes)
                        ),
                    });
                    let shortfall = preview.shortfall();
                    if let Some(missing) = shortfall {
                        ui.label(if preview.free_bytes.is_some() {
                            format!("Not enough space: {} more is needed.", megabytes(missing))
                        } else {
                            "Free space could not be measured, so nothing is installed.".into()
                        });
                    }
                    ui.label(wording::ORIGINALS_NOTE);
                    ui.label(wording::PREVIEW_CONFIRM_NOTE);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                shortfall.is_none(),
                                egui::Button::new(wording::INSTALL_NOW),
                            )
                            .clicked()
                        {
                            next = Some(Flow::Starting);
                        }
                        if ui.button(wording::CANCEL).clicked() {
                            next = Some(Flow::Idle);
                        }
                    });
                    ui.small(wording::INSTALL_NOW_NOTE);
                }
                Flow::Starting => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(wording::STARTING);
                        if ui.button(wording::CANCEL).clicked() {
                            next = Some(Flow::Idle);
                        }
                    });
                }
                Flow::Open(_) => {
                    ui.horizontal_wrapped(|ui| {
                        ui.spinner();
                        ui.label(wording::OPEN);
                    });
                    if ui
                        .button(wording::STOP_WAITING)
                        .on_hover_text(wording::STOP_WAITING_HOVER)
                        .clicked()
                    {
                        // The watch is dropped; RPCS3 itself is not signalled.
                        next = Some(Flow::Result(wording::STOPPED_WAITING.into()));
                    }
                }
                Flow::Checking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(wording::CHECKING);
                    });
                }
            }
        });
        if let Some(flow) = next {
            // Everything is checked again, off this thread, before RPCS3 is
            // started: the package, the emulator and the space.
            let starting = matches!(flow, Flow::Starting);
            self.flow = flow;
            if starting {
                self.ask(Then::StartInstall, &repaint);
            }
        }
        if play {
            // Checked again first; the game starts when the answer is in.
            self.ask(Then::Play, &repaint);
        }
        if again {
            self.flow = Flow::Idle;
            self.ask(Then::Show, &repaint);
        }
    }

    /// Starts the installed game in RPCS3, from the check that has just
    /// come back; the title must be the one this package installs.
    fn play(&self) -> Result<WatchedProcess, String> {
        let Some(Checked {
            fact: Ok((fact, _)),
            emulator: Ok(emulator),
            ..
        }) = &self.checked
        else {
            return Err("the package or RPCS3 can no longer be checked".into());
        };
        let title_id = fact
            .title_id
            .as_deref()
            .ok_or("the package does not name its game")?;
        let command =
            installed_ps3_title_play_command(&emulator.binding, &emulator.dev_hdd0, title_id)?;
        spawn_watched_process(&command).map_err(|error| error.to_string())
    }

    /// Starts RPCS3's own installer for the package, from the check that
    /// has just come back: the package, the emulator and the space.
    fn start(&self) -> Flow {
        let Some(checked) = &self.checked else {
            return Flow::Idle;
        };
        let could_not =
            |reason: String| Flow::Result(format!("{}{reason}", wording::RESULT_COULD_NOT_START));
        let (Ok((_, real)), Ok(emulator)) = (&checked.fact, &checked.emulator) else {
            return could_not(checked.status.sentence());
        };
        if !checked.status.can_install() {
            return could_not(checked.status.sentence());
        }
        if checked
            .preview
            .as_ref()
            .is_none_or(|preview| preview.shortfall().is_some())
        {
            return could_not("there is no longer enough free space".into());
        }
        let command = match rpcs3_install_package_command(&emulator.binding, real) {
            Ok(command) => command,
            Err(refusal) => return could_not(refusal.to_string()),
        };
        match spawn_watched_process(&command) {
            Ok(process) => Flow::Open(Box::new(process)),
            Err(error) => could_not(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ps4_package_is_told_apart_from_a_ps3_package_by_its_header() {
        assert!(is_ps4_package_header(b"\x7FCNT\0\0\0\x01"));
        assert!(!is_ps4_package_header(b"\x7FPKG\x80\0\0\x01"));
        assert!(!is_ps4_package_header(b"\x7FCN"));
        assert!(!is_ps4_package_header(b""));
    }

    #[test]
    fn a_ps4_package_row_gets_the_plain_sentence_and_a_ps3_one_keeps_its_panel() {
        let folder = tempfile::tempdir().unwrap();
        let ps4 = folder.path().join("Game.pkg");
        std::fs::write(&ps4, b"\x7FCNT\0\0\0\x01rest").unwrap();
        let checked = check(&ps4, None);
        assert!(checked.ps4);
        let other = folder.path().join("Other.pkg");
        std::fs::write(&other, b"not a package at all").unwrap();
        let checked = check(&other, None);
        assert!(!checked.ps4);
        assert!(matches!(
            checked.status,
            Ps3PackageStatus::CouldNotBeChecked(_)
        ));
    }

    use archivefs_core::save_library::storage::Storage;
    use archivefs_core::source_availability::Availability;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// One frame of the panel for `path`.
    fn frame(ctx: &egui::Context, controller: &mut Controller, path: Option<&Path>) {
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| controller.show(ui, path));
        });
    }

    /// Frames until `done`, for at most ten seconds.
    fn frames_until(
        ctx: &egui::Context,
        controller: &mut Controller,
        path: &Path,
        done: impl Fn(&Controller) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(controller) {
            assert!(Instant::now() < deadline, "the check never came back");
            std::thread::sleep(Duration::from_millis(5));
            frame(ctx, controller, Some(path));
        }
    }

    /// A check that records what it was asked and on which thread, and does
    /// not return until it is let go: a package on storage that hangs.
    struct HeldCheck {
        calls: Arc<Mutex<Vec<(PathBuf, std::thread::ThreadId)>>>,
        started: Arc<AtomicUsize>,
        release: mpsc::Sender<()>,
    }

    fn held_checker() -> (Checker, HeldCheck) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(AtomicUsize::new(0));
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let (seen, count) = (Arc::clone(&calls), Arc::clone(&started));
        let checker: Checker = Arc::new(move |row: &Path| {
            seen.lock()
                .unwrap()
                .push((row.to_path_buf(), std::thread::current().id()));
            count.fetch_add(1, Ordering::SeqCst);
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(30));
            Checked::refused(format!("checked {}", row.display()), None)
        });
        (
            checker,
            HeldCheck {
                calls,
                started,
                release,
            },
        )
    }

    /// Owner 2026-12-05: nothing that can block is read on the interface
    /// thread. The check behind this panel hangs; every frame still returns
    /// and the panel says it is checking.
    #[test]
    fn selecting_a_package_never_checks_it_on_the_interface_thread() {
        let (checker, held) = held_checker();
        let mut controller = Controller::with_checker(checker);
        let ctx = egui::Context::default();
        let package = PathBuf::from("/games/ps3/Game.pkg");
        let began = Instant::now();
        for _ in 0..3 {
            frame(&ctx, &mut controller, Some(&package));
        }
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "frames wait for nothing"
        );
        assert!(controller.waiting);
        assert!(controller.checked.is_none());
        // The hung check is on a thread of its own, and there is one of it.
        let deadline = Instant::now() + Duration::from_secs(10);
        while held.started.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the worker never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        {
            let calls = held.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, package);
            assert_ne!(calls[0].1, std::thread::current().id());
        }
        held.release.send(()).unwrap();
        frames_until(&ctx, &mut controller, &package, |c| c.checked.is_some());
        assert!(!controller.waiting);
        assert_eq!(
            controller.checked.as_ref().unwrap().status,
            Ps3PackageStatus::CouldNotBeChecked("checked /games/ps3/Game.pkg".into())
        );
    }

    /// Moving on while a check hangs starts no second check; the late
    /// answer for the package left behind is dropped, and the package now
    /// shown is checked once the worker is back.
    #[test]
    fn a_late_answer_for_another_package_is_dropped_and_checks_never_pile_up() {
        let (checker, held) = held_checker();
        let mut controller = Controller::with_checker(checker);
        let ctx = egui::Context::default();
        let first = PathBuf::from("/games/ps3/First.pkg");
        let second = PathBuf::from("/games/ps3/Second.pkg");
        frame(&ctx, &mut controller, Some(&first));
        for _ in 0..5 {
            frame(&ctx, &mut controller, Some(&second));
            frame(&ctx, &mut controller, Some(&first));
        }
        frame(&ctx, &mut controller, Some(&second));
        let deadline = Instant::now() + Duration::from_secs(10);
        while held.started.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the worker never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            held.started.load(Ordering::SeqCst),
            1,
            "one check out at a time, however often the selection changes"
        );
        assert!(controller.checked.is_none());
        // The first package's check comes back: not shown for the second.
        held.release.send(()).unwrap();
        held.release.send(()).unwrap();
        frames_until(&ctx, &mut controller, &second, |c| c.checked.is_some());
        assert_eq!(
            controller.checked.as_ref().unwrap().status,
            Ps3PackageStatus::CouldNotBeChecked("checked /games/ps3/Second.pkg".into())
        );
        let calls = held.calls.lock().unwrap();
        assert_eq!(
            calls.iter().map(|call| call.0.clone()).collect::<Vec<_>>(),
            vec![first, second]
        );
    }

    /// A row that is not a package asks for nothing.
    #[test]
    fn a_row_that_is_not_a_package_is_never_checked() {
        let (checker, held) = held_checker();
        let mut controller = Controller::with_checker(checker);
        let ctx = egui::Context::default();
        frame(
            &ctx,
            &mut controller,
            Some(Path::new("/games/ps3/Game.iso")),
        );
        frame(&ctx, &mut controller, None);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(held.started.load(Ordering::SeqCst), 0);
        assert!(!controller.waiting);
    }

    /// A package on storage the shared reader finds not delivering is
    /// refused with its reason and is not opened: the file here is a real
    /// PS4 package, which an opened header would have told apart.
    #[test]
    fn a_package_on_storage_that_is_not_delivering_is_not_opened() {
        let folder = tempfile::tempdir().unwrap();
        let package = folder.path().join("Game.pkg");
        std::fs::write(&package, b"\x7FCNT\0\0\0\x01rest").unwrap();
        let asked = Mutex::new(Vec::new());
        let probe = |path: &Path| {
            asked.lock().unwrap().push(path.to_path_buf());
            ProbeResult {
                availability: Availability::AgedOut,
                storage: Storage::Remote,
                elapsed: Duration::from_secs(8),
                bytes_read: 0,
                reader_ended: true,
                detail: "Listed, but its data did not arrive.".into(),
            }
        };
        let checked = check(&package, Some(&probe));
        assert_eq!(*asked.lock().unwrap(), vec![package.clone()]);
        assert!(!checked.ps4, "the header was not read");
        assert_eq!(
            checked.refusal,
            Some((
                "This package could not be opened because the drive or folder it is on is not \
                 responding. Nothing was changed."
                    .into(),
                Some("Listed, but its data did not arrive.".into())
            ))
        );
        assert!(checked.preview.is_none());
        // Storage that answers is read as before.
        let delivering = |_: &Path| ProbeResult {
            availability: Availability::Available,
            storage: Storage::Remote,
            elapsed: Duration::ZERO,
            bytes_read: 16,
            reader_ended: true,
            detail: "Answered.".into(),
        };
        assert!(check(&package, Some(&delivering)).ps4);
    }

    /// A package behind a link that leads nowhere gets the same plain
    /// sentence as the readiness card.
    #[test]
    fn a_package_behind_a_dead_link_is_refused_in_plain_words() {
        let folder = tempfile::tempdir().unwrap();
        let link = folder.path().join("Game.pkg");
        std::os::unix::fs::symlink(folder.path().join("gone.pkg"), &link).unwrap();
        let checked = check(&link, None);
        assert_eq!(
            checked.refusal,
            Some((
                "The drive or folder this game is on cannot be reached. The drive may not be \
                 connected, or the folder may have been moved. Nothing was changed."
                    .into(),
                None
            ))
        );
        assert!(link.is_symlink());
    }

    /// MERCURY 2026-12-05: the panel never sits on "Checking this package…"
    /// for ever. A check that does not come back in time is given up with
    /// the plain sentence and Check again; asking again while that worker
    /// is still stuck starts no second worker, and its late answer is
    /// dropped.
    #[test]
    fn a_check_that_never_comes_back_is_given_up_and_no_second_worker_starts() {
        let (checker, held) = held_checker();
        let mut controller = Controller::with_checker(checker);
        controller.patience = Duration::from_millis(40);
        let ctx = egui::Context::default();
        let package = PathBuf::from("/games/ps3/Game.pkg");
        frame(&ctx, &mut controller, Some(&package));
        assert!(controller.waiting);
        std::thread::sleep(Duration::from_millis(60));
        frame(&ctx, &mut controller, Some(&package));
        assert!(!controller.waiting);
        let stalled = Some((
            "This package could not be opened because the drive or folder it is on is not \
             responding. Nothing was changed."
                .to_string(),
            Some("The check did not come back within 0 seconds.".to_string()),
        ));
        assert_eq!(controller.checked.as_ref().unwrap().refusal, stalled);
        // Check again while the first worker is still stuck: asked, but no
        // second worker; it is given up the same way.
        controller.ask(Then::Show, &ctx);
        frame(&ctx, &mut controller, Some(&package));
        std::thread::sleep(Duration::from_millis(60));
        frame(&ctx, &mut controller, Some(&package));
        assert_eq!(held.started.load(Ordering::SeqCst), 1);
        assert!(controller.in_flight.is_some());
        assert_eq!(controller.checked.as_ref().unwrap().refusal, stalled);
        // The stuck worker ends at last: its answer is not shown, and the
        // next Check again gets a worker of its own.
        held.release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while controller.in_flight.is_some() {
            assert!(Instant::now() < deadline, "the worker never ended");
            std::thread::sleep(Duration::from_millis(5));
            frame(&ctx, &mut controller, Some(&package));
        }
        assert_eq!(controller.checked.as_ref().unwrap().refusal, stalled);
        controller.patience = Duration::from_secs(30);
        controller.ask(Then::Show, &ctx);
        held.release.send(()).unwrap();
        frames_until(&ctx, &mut controller, &package, |c| !c.waiting);
        assert_eq!(held.started.load(Ordering::SeqCst), 2);
        assert_eq!(
            controller.checked.as_ref().unwrap().refusal,
            Some(("checked /games/ps3/Game.pkg".into(), None))
        );
    }
}
