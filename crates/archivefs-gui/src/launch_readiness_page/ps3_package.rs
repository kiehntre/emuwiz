//! PS3 package games on the launch page: one status, and Install Game through
//! RPCS3's own installer.
//!
//! EmuWiz never unpacks a package and never writes into the RPCS3 profile.
//! "Install now" starts `rpcs3 --installpkg <file>`; RPCS3 asks the player to
//! confirm and reports no progress, so the row shows the state only and the
//! result is read back from the profile when RPCS3 closes.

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
}

fn check(row: &Path) -> Checked {
    let fact = observe(row);
    let emulator = find_emulator();
    let status = match (&fact, &emulator) {
        (Err(reason), _) => Ps3PackageStatus::CouldNotBeChecked(reason.clone()),
        (Ok(_), Err(reason)) => Ps3PackageStatus::CouldNotBeChecked(reason.clone()),
        (Ok((fact, _)), Ok(emulator)) => ps3_package_status(&Ok(fact.clone()), &emulator.dev_hdd0),
    };
    Checked {
        ps4: fact.is_err() && row_is_ps4_package(row),
        fact,
        emulator,
        status,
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

#[derive(Default)]
pub(crate) struct Controller {
    path: Option<PathBuf>,
    checked: Option<Checked>,
    flow: Flow,
    /// RPCS3 started by Play for the installed game; only watched.
    playing: Option<Box<WatchedProcess>>,
}

fn megabytes(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
}

impl Controller {
    fn recheck(&mut self) {
        self.checked = self.path.as_deref().map(check);
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, path: Option<&Path>) {
        let path = path.filter(|path| is_package(path));
        if self.path.as_deref() != path {
            // RPCS3, if open for another package, is left alone: only the
            // watch on it ends.
            self.path = path.map(Path::to_path_buf);
            self.flow = Flow::Idle;
            self.recheck();
        }
        if self.path.is_none() {
            return;
        }
        // A step that only announces itself for one frame.
        match std::mem::take(&mut self.flow) {
            Flow::Starting => self.flow = self.start(),
            Flow::Checking => {
                self.recheck();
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
                    ui.ctx().request_repaint();
                } else {
                    self.flow = Flow::Open(process);
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(500));
                }
            }
            other => self.flow = other,
        }
        let Some(checked) = &self.checked else {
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
                            && let (Ok((fact, _)), Ok(emulator)) =
                                (&checked.fact, &checked.emulator)
                        {
                            next = Some(Flow::Preview(Ps3InstallPreview::measure(
                                &emulator.dev_hdd0,
                                fact,
                            )));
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
        if play {
            match self.play() {
                Ok(process) => self.playing = Some(Box::new(process)),
                Err(reason) => {
                    self.flow =
                        Flow::Result(format!("{}{reason}", wording::RESULT_COULD_NOT_START));
                }
            }
        }
        if again {
            self.flow = Flow::Idle;
            self.recheck();
        }
    }

    /// Starts the installed game in RPCS3. Everything is checked again
    /// first; the title must be the one this package installs.
    fn play(&mut self) -> Result<WatchedProcess, String> {
        self.recheck();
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

    /// Starts RPCS3's own installer for the checked package. Everything is
    /// checked again first: the package, the emulator and the space.
    fn start(&mut self) -> Flow {
        self.recheck();
        let Some(checked) = &self.checked else {
            return Flow::Idle;
        };
        let could_not =
            |reason: String| Flow::Result(format!("{}{reason}", wording::RESULT_COULD_NOT_START));
        let (Ok((fact, real)), Ok(emulator)) = (&checked.fact, &checked.emulator) else {
            return could_not(checked.status.sentence());
        };
        if !checked.status.can_install() {
            return could_not(checked.status.sentence());
        }
        if Ps3InstallPreview::measure(&emulator.dev_hdd0, fact)
            .shortfall()
            .is_some()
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
        let checked = check(&ps4);
        assert!(checked.ps4);
        let other = folder.path().join("Other.pkg");
        std::fs::write(&other, b"not a package at all").unwrap();
        let checked = check(&other);
        assert!(!checked.ps4);
        assert!(matches!(
            checked.status,
            Ps3PackageStatus::CouldNotBeChecked(_)
        ));
    }
}
