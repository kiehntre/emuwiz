//! History's "Interrupted installs": a cheat or mod install whose folder is
//! gone cannot be checked, so it is reported at every start. Here its record
//! is reviewed and set aside, or put back (#390). Every look at the install
//! folder runs off the interface thread: the folder may be on a lost drive.
use super::NativeWorkflows;
use crate::ui::components as widgets;
use archivefs_core::patch_manager as patches;
use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Default)]
pub(super) struct State {
    /// Records set aside and installs still reported, once read.
    listed: Option<Listed>,
    work: Option<Receiver<Done>>,
    reviewing: Option<String>,
    said: Option<Result<String, String>>,
}

#[derive(Default)]
struct Listed {
    unreachable: Vec<patches::UnreachableInstall>,
    set_aside: Vec<patches::SetAsideInstall>,
}

/// What is listed now, and what an action said.
type Done = (Listed, Option<Result<String, String>>);

enum Act {
    Look,
    SetAside(Box<patches::UnreachableInstall>),
    PutBack(PathBuf),
}

impl State {
    fn busy(&self) -> bool {
        self.work.is_some()
    }

    fn start(&mut self, context: &egui::Context, act: Act) {
        if self.busy() {
            return;
        }
        let Some((history, _)) =
            crate::cheats_mods::duckstation_environment::shared_history_roots()
        else {
            self.listed = Some(Listed::default());
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.work = Some(receiver);
        let context = context.clone();
        std::thread::spawn(move || {
            let said = match act {
                Act::Look => None,
                Act::SetAside(install) => Some(
                    patches::set_aside_unreachable_install(&history, &install).map(|kept| {
                        format!(
                            "The record was set aside, not deleted: {}. Backups and game files were not touched.",
                            kept.display()
                        )
                    }),
                ),
                Act::PutBack(record) => Some(
                    patches::put_back_set_aside_install(&history, &record)
                        .map(|()| "The record was put back and will be checked again.".into()),
                ),
            };
            let listed = Listed {
                unreachable: patches::unreachable_installs(&history),
                set_aside: patches::review_set_aside_installs(&history),
            };
            let _ = sender.send((listed, said));
            context.request_repaint();
        });
    }

    /// True after an attempt to move a record, whatever came of it: refused
    /// because the folder is back, the install must be checked now.
    fn poll(&mut self) -> bool {
        let Some(receiver) = &self.work else {
            return false;
        };
        match receiver.try_recv() {
            Ok((listed, said)) => {
                let moved = said.is_some();
                self.listed = Some(listed);
                if said.is_some() {
                    self.said = said;
                    self.reviewing = None;
                }
                self.work = None;
                moved
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.said = Some(Err(
                    "The check stopped unexpectedly. Nothing more was changed.".into(),
                ));
                self.listed = Some(Listed::default());
                self.work = None;
                false
            }
        }
    }
}

impl NativeWorkflows {
    pub(in crate::gui_v2) fn show_interrupted_installs(&mut self, ui: &mut egui::Ui) {
        let moved = self.interrupted_installs.poll();
        if moved {
            self.app.start_startup_shared_recovery(ui.ctx().clone());
        }
        let state = &mut self.interrupted_installs;
        if state.listed.is_none() {
            state.start(ui.ctx(), Act::Look);
        }
        let empty = state
            .listed
            .as_ref()
            .is_none_or(|l| l.unreachable.is_empty() && l.set_aside.is_empty());
        if empty && state.said.is_none() {
            return;
        }
        ui.heading("Interrupted installs");
        match &state.said {
            Some(Ok(text)) => widgets::banner(ui, "Done", text, widgets::StatusTone::Success),
            Some(Err(text)) => {
                widgets::banner(ui, "Not changed", text, widgets::StatusTone::Warning);
            }
            None => {}
        }
        let idle = !state.busy();
        let mut act = None;
        if let Some(listed) = &state.listed {
            for install in &listed.unreachable {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.strong(format!("Interrupted install {}", install.operation_id));
                    ui.label(format!(
                        "EmuWiz cannot check it: {} no longer exists or cannot be opened safely. If it is on a drive that is not connected, connect it and restart EmuWiz instead.",
                        install.install_folder.display()
                    ));
                    ui.label(format!("Record: {}", install.record.display()));
                    if state.reviewing.as_ref() != Some(&install.operation_id) {
                        if ui
                            .add_enabled(idle, egui::Button::new("Review this record"))
                            .clicked()
                        {
                            state.reviewing = Some(install.operation_id.clone());
                        }
                        return;
                    }
                    for file in &install.files {
                        ui.label(match (&file.backup, file.backup_present) {
                            (Some(backup), true) => format!(
                                "{}: EmuWiz kept the earlier file at {}",
                                file.destination.display(),
                                backup.display()
                            ),
                            (Some(backup), false) => format!(
                                "{}: the recorded backup {} was not found",
                                file.destination.display(),
                                backup.display()
                            ),
                            (None, _) => {
                                format!("{}: no backup recorded", file.destination.display())
                            }
                        });
                    }
                    ui.label("Setting it aside stops the warning. The record is moved, not deleted, and can be put back here. Backups and game files are not touched.");
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(idle, egui::Button::new("Set this record aside"))
                            .clicked()
                        {
                            act = Some(Act::SetAside(Box::new(install.clone())));
                        }
                        if ui.button("Keep it").clicked() {
                            state.reviewing = None;
                        }
                    });
                });
            }
            for kept in &listed.set_aside {
                let record = &kept.record;
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("Set aside: {}", record.display()));
                    if let Some(folder) = &kept.install_folder {
                        ui.label(if kept.folder_is_back {
                            format!(
                                "{} is available again: put this record back to check the install.",
                                folder.display()
                            )
                        } else {
                            format!("Install folder: {}", folder.display())
                        });
                    }
                    if ui
                        .add_enabled(idle, egui::Button::new("Put back"))
                        .clicked()
                    {
                        act = Some(Act::PutBack(record.clone()));
                    }
                });
            }
        }
        if let Some(act) = act {
            state.said = None;
            state.start(ui.ctx(), act);
        }
    }

    #[cfg(test)]
    pub(in crate::gui_v2) fn interrupted_installs_idle(&self) -> bool {
        !self.interrupted_installs.busy() && self.interrupted_installs.listed.is_some()
    }
}
