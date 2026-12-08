//! PS3 package games on the launch page: one status, and Install Game through
//! RPCS3's own installer.
//!
//! EmuWiz never unpacks a package and never writes into the RPCS3 profile.
//! "Install now" starts `rpcs3 --installpkg <file>`; RPCS3 asks the player to
//! confirm and reports no progress, so the row shows the state only and the
//! result is read back from the profile when RPCS3 closes.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use archivefs_core::launch::process_spawn::{WatchedProcess, spawn_watched_process};
use archivefs_core::launch::rpcs3_installed::{Rpcs3HddLocation, rpcs3_dev_hdd0_location};
use archivefs_core::launch::rpcs3_packages::{
    Ps3InstallPreview, Ps3PackageStatus, installed_ps3_title_play_command, ps3_package_status,
    rpcs3_install_package_command, wording,
};
use archivefs_core::patch_manager::{
    Rpcs3LaunchBinding, Rpcs3ProfileDiscoveryRoots, discover_rpcs3_profiles,
    resolve_rpcs3_native_launch_binding,
};
use archivefs_core::ps3_packages::PackageFact;
use eframe::egui;

pub(crate) fn is_package(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pkg"))
}

/// The RPCS3 the package would be installed with.
struct Emulator {
    binding: Rpcs3LaunchBinding,
    dev_hdd0: PathBuf,
}

/// Where RPCS3 keeps `dev_hdd0` for this profile: the folder its own
/// `vfs.yml` names, not necessarily `<profile>/dev_hdd0`.
fn dev_hdd0_of(configuration_path: &Path) -> Result<PathBuf, String> {
    match rpcs3_dev_hdd0_location(configuration_path) {
        Rpcs3HddLocation::Default(path) | Rpcs3HddLocation::Custom(path) => Ok(path),
        Rpcs3HddLocation::Unresolved(reason) => Err(reason),
    }
}

fn find_emulator() -> Result<Emulator, String> {
    let roots = Rpcs3ProfileDiscoveryRoots::from_environment()
        .map_err(|_| "RPCS3 could not be looked for: the home folder is not known.".to_string())?;
    let mut unresolved = None;
    for profile in discover_rpcs3_profiles(&roots)
        .profiles
        .into_iter()
        .filter(|profile| profile.eligible)
    {
        let Ok(binding) = resolve_rpcs3_native_launch_binding(&profile) else {
            continue;
        };
        match dev_hdd0_of(&profile.configuration_path) {
            Ok(dev_hdd0) => return Ok(Emulator { binding, dev_hdd0 }),
            Err(reason) => unresolved = Some(reason),
        }
    }
    Err(unresolved
        .unwrap_or_else(|| "RPCS3 was not found. Set it up in Emulator Setup first.".into()))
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

/// The title ID a Library package row states in its own header, read at the
/// package's real place when the row is reached through a library link. One
/// bounded header read; call it from a background worker.
pub(crate) fn package_title_id(row: &Path) -> Option<String> {
    archivefs_core::ps3_packages::observe_package_row(row)
        .ok()?
        .title_id
}

struct Checked {
    fact: Result<(PackageFact, PathBuf), String>,
    emulator: Result<Emulator, String>,
    status: Ps3PackageStatus,
    /// Measured with the check (free space is a filesystem call), so the
    /// window never measures anything itself.
    preview: Option<Ps3InstallPreview>,
}

impl Checked {
    fn failed(reason: &str) -> Self {
        Self {
            fact: Err(reason.to_string()),
            emulator: Err(reason.to_string()),
            status: Ps3PackageStatus::CouldNotBeChecked(reason.to_string()),
            preview: None,
        }
    }
}

/// Everything that touches the package or the profile. Runs on a worker
/// thread only: the package may sit on slow or remote storage.
fn check(row: &Path) -> Checked {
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
        fact,
        emulator,
        status,
        preview,
    }
}

#[derive(Default)]
enum Flow {
    #[default]
    Idle,
    Preview(Ps3InstallPreview),
    /// Shown for one frame before RPCS3 is started; Cancel still works here.
    Starting,
    Open(Box<WatchedProcess>),
    /// Shown for one frame before the profile is read again.
    Checking,
    Result(String),
}

pub(crate) struct Controller {
    path: Option<PathBuf>,
    /// The latest finished check of `path`; `None` while one is wanted or
    /// running.
    checked: Option<Checked>,
    flow: Flow,
    /// RPCS3 started by Play for the installed game; only watched.
    playing: Option<Box<WatchedProcess>>,
    /// The one check worker in flight, with the package it reads.
    running: Option<(PathBuf, mpsc::Receiver<Checked>)>,
    /// A fresh check is wanted; it starts once no worker is in flight.
    queued: bool,
    /// Play was pressed: it starts when the fresh check says it still can.
    play_wanted: bool,
    checker: fn(&Path) -> Checked,
}

impl Default for Controller {
    fn default() -> Self {
        Self {
            path: None,
            checked: None,
            flow: Flow::Idle,
            playing: None,
            running: None,
            queued: false,
            play_wanted: false,
            checker: check,
        }
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
}

const CHECKING_PACKAGE: &str = "Checking the package…";
const POLL: std::time::Duration = std::time::Duration::from_millis(150);

impl Controller {
    /// Wants a fresh check. Nothing is read here; a worker does it.
    fn request_check(&mut self) {
        self.checked = None;
        self.queued = true;
    }

    /// Collects a finished check and starts a wanted one: never more than
    /// one worker at a time, so a stalled package cannot pile up threads.
    fn poll_check(&mut self, context: &egui::Context) {
        if let Some((from, receiver)) = self.running.take() {
            match receiver.try_recv() {
                Ok(done) => {
                    // A result that is not for the current package, or that
                    // a newer request has overtaken, is dropped.
                    if !self.queued && self.path.as_deref() == Some(from.as_path()) {
                        self.checked = Some(done);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if !self.queued {
                        self.checked = Some(Checked::failed("the package check stopped"));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.running = Some((from, receiver));
                    context.request_repaint_after(POLL);
                }
            }
        }
        if self.running.is_none()
            && self.queued
            && let Some(path) = self.path.clone()
        {
            self.queued = false;
            let (sender, receiver) = mpsc::channel();
            let (checker, repaint, row) = (self.checker, context.clone(), path.clone());
            crate::gui_v2::backend::spawn_worker(move || {
                let _ = sender.send(checker(&row));
                repaint.request_repaint();
            });
            self.running = Some((path, receiver));
            context.request_repaint_after(POLL);
        }
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, path: Option<&Path>) {
        let path = path.filter(|path| is_package(path));
        if self.path.as_deref() != path {
            // RPCS3, if open for another package, is left alone: only the
            // watch on it ends.
            self.path = path.map(Path::to_path_buf);
            self.flow = Flow::Idle;
            self.play_wanted = false;
            self.request_check();
        }
        if self.path.is_none() {
            return;
        }
        self.poll_check(ui.ctx());
        // A step that waits for a fresh check, then goes on.
        match std::mem::take(&mut self.flow) {
            Flow::Starting if self.checked.is_some() => self.flow = self.start(),
            Flow::Checking if self.checked.is_some() => {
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
            Flow::Open(mut process) => {
                if process.poll().is_some() {
                    self.flow = Flow::Checking;
                    self.request_check();
                    ui.ctx().request_repaint();
                } else {
                    self.flow = Flow::Open(process);
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(500));
                }
            }
            other => self.flow = other,
        }
        if self.play_wanted && self.checked.is_some() {
            self.play_wanted = false;
            match self.play() {
                Ok(process) => self.playing = Some(Box::new(process)),
                Err(reason) => {
                    self.flow =
                        Flow::Result(format!("{}{reason}", wording::RESULT_COULD_NOT_START));
                }
            }
        }
        self.poll_check(ui.ctx());
        let mut next: Option<Flow> = None;
        let Some(checked) = &self.checked else {
            // The check is running on a worker; the window stays usable.
            ui.group(|ui| {
                ui.strong("PS3 package game");
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(CHECKING_PACKAGE);
                    if matches!(self.flow, Flow::Starting) && ui.button(wording::CANCEL).clicked() {
                        next = Some(Flow::Idle);
                    }
                });
            });
            if let Some(flow) = next {
                self.flow = flow;
            }
            return;
        };
        let mut again = false;
        let mut play = false;
        let mut install_now = false;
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
            ui.label(checked.status.sentence());
            if let Ps3PackageStatus::Incomplete(missing) = &checked.status {
                for item in missing {
                    ui.label(item);
                }
                ui.label(wording::INCOMPLETE_REMEDY);
            }
            match &self.flow {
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
                            && ui.button(wording::INSTALL_GAME).clicked()
                            && let Some(preview) = &checked.preview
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
                            install_now = true;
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
                    ui.ctx().request_repaint();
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
                    ui.ctx().request_repaint();
                }
            }
        });
        if let Some(flow) = next {
            self.flow = flow;
        }
        if install_now {
            self.request_check();
        }
        if play {
            self.play_wanted = true;
            self.request_check();
        }
        if again {
            self.flow = Flow::Idle;
            self.request_check();
        }
    }

    /// Starts the installed game in RPCS3, from the fresh check Play asked
    /// for; the title must be the one this package installs.
    fn play(&mut self) -> Result<WatchedProcess, String> {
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

    /// Starts RPCS3's own installer for the package, from the fresh check
    /// Install now asked for: the package, the emulator and the space.
    fn start(&mut self) -> Flow {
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
        if !checked
            .preview
            .as_ref()
            .is_some_and(|preview| preview.shortfall().is_none())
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
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    static RELEASE: AtomicBool = AtomicBool::new(false);

    /// A package on a stalled mount: answers only when the test lets it.
    fn stalled(_: &Path) -> Checked {
        let started = Instant::now();
        while !RELEASE.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Checked::failed("stalled package answered")
    }

    fn frame(context: &egui::Context, controller: &mut Controller, path: &Path) {
        let _ = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| controller.show(ui, Some(path)));
        });
    }

    #[test]
    fn a_stalled_package_check_never_blocks_the_window_and_the_result_arrives_later() {
        let context = egui::Context::default();
        let mut controller = Controller {
            checker: stalled,
            ..Controller::default()
        };
        let path = Path::new("/never/read/game.pkg");
        let started = Instant::now();
        for _ in 0..3 {
            frame(&context, &mut controller, path);
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "frames waited for the package"
        );
        assert!(controller.checked.is_none(), "still checking");
        assert!(controller.running.is_some());
        RELEASE.store(true, Ordering::SeqCst);
        let waited = Instant::now();
        while controller.checked.is_none() && waited.elapsed() < Duration::from_secs(10) {
            frame(&context, &mut controller, path);
            std::thread::sleep(Duration::from_millis(10));
        }
        let checked = controller.checked.as_ref().expect("the check finished");
        assert!(matches!(
            checked.status,
            Ps3PackageStatus::CouldNotBeChecked(_)
        ));
    }

    #[test]
    fn the_game_folder_is_the_one_rpcs3s_own_vfs_file_names() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("rpcs3");
        std::fs::create_dir_all(&profile).unwrap();
        assert_eq!(dev_hdd0_of(&profile), Ok(profile.join("dev_hdd0")));
        let elsewhere = dir.path().join("bigdisk").join("hdd");
        std::fs::write(
            profile.join("vfs.yml"),
            format!("/dev_hdd0/: {}/\n", elsewhere.display()),
        )
        .unwrap();
        assert_eq!(dev_hdd0_of(&profile), Ok(elsewhere));
        std::fs::write(profile.join("vfs.yml"), "/dev_hdd0/: relative/place\n").unwrap();
        assert!(dev_hdd0_of(&profile).is_err());
    }
}
