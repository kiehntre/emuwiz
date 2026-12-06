//! GUI-v2 History: link repairs from "Library files check" → "Repair links",
//! one row each. No record or Undo engine of its own: the rows are the
//! repair receipts (`link_repair::link_repair_records`) and Undo is
//! `link_repair::undo_link_repair`, the same call the Repair links screen
//! makes. Undo marks the receipt undone, so it is offered once, from either
//! place, and both show it as undone afterwards.
//!
//! "Finalise…" is the owner's explicit way to stop keeping a repair undoable:
//! it removes the original links kept for Undo (`finalise_link_repair`, which
//! ends Undo atomically first). It never happens by itself, and the page says
//! that it cannot be undone.
//!
//! Reading, undoing and finalising run off the UI thread.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use archivefs_core::repair::link_repair::{
    FinaliseOutcome, LinkRepairRecord, finalise_link_repair, link_repair_records, undo_link_repair,
};
use eframe::egui;

use super::history_view::format_time;

/// How stale the list may get while the page stays open.
const REFRESH_AFTER: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct State {
    records: Vec<LinkRepairRecord>,
    loading: Option<Receiver<Vec<LinkRepairRecord>>>,
    undoing: Option<(PathBuf, Receiver<Result<usize, String>>)>,
    finalising: Option<(PathBuf, Receiver<Result<FinaliseOutcome, String>>)>,
    confirm_finalise: Option<PathBuf>,
    loaded_at: Option<Instant>,
    confirm: Option<PathBuf>,
    /// Keyed by the repair ([`repair_key`]), not its receipt's file name,
    /// which changes when it is undone or finalised.
    notice: Option<(String, Result<String, String>)>,
    #[cfg(test)]
    pub(super) test_dir: Option<PathBuf>,
}

/// What identifies one repair across its receipt's renames.
fn repair_key(path: &std::path::Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    for suffix in [
        ".finalised.json",
        ".finalising.json",
        ".undone.json",
        ".json",
    ] {
        if let Some(stem) = name.strip_suffix(suffix) {
            return stem.to_string();
        }
    }
    name
}

impl State {
    fn dir(&self) -> Option<PathBuf> {
        #[cfg(test)]
        {
            self.test_dir.clone()
        }
        #[cfg(not(test))]
        archivefs_core::repair::link_repair::default_link_repair_dir().ok()
    }

    pub(super) fn poll(&mut self, context: &egui::Context) {
        if let Some((path, receiver)) = &self.undoing {
            let path = path.clone();
            let finished = match receiver.try_recv() {
                Ok(result) => Some(result.map(|changed| {
                    format!(
                        "Undone: {changed} repaired link{} are back exactly as they were.",
                        if changed == 1 { "" } else { "s" }
                    )
                })),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(
                    "Undo stopped unexpectedly; it can be tried again.".into(),
                )),
            };
            if let Some(result) = finished {
                self.notice = Some((repair_key(&path), result));
                self.undoing = None;
                self.loading = None;
                self.ensure_fresh(context, true);
            }
        }
        if let Some((path, receiver)) = &self.finalising {
            let path = path.clone();
            let finished = match receiver.try_recv() {
                Ok(result) => Some(result.and_then(|outcome| {
                    let plural = |count: usize| if count == 1 { "link" } else { "links" };
                    if outcome.kept.is_empty() {
                        Ok(format!(
                            "Finalised: {} original {} kept for Undo {} removed. This repair \
                             can no longer be undone.",
                            outcome.removed,
                            plural(outcome.removed),
                            if outcome.removed == 1 { "was" } else { "were" }
                        ))
                    } else {
                        Err(format!(
                            "{} original {} removed; {} {} left where {} because {} could not be \
                             proved to be the link EmuWiz kept (first: {}). This repair can no \
                             longer be undone. Use \"Finish removing\" to try again.",
                            outcome.removed,
                            plural(outcome.removed),
                            outcome.kept.len(),
                            plural(outcome.kept.len()),
                            if outcome.kept.len() == 1 {
                                "it is"
                            } else {
                                "they are"
                            },
                            if outcome.kept.len() == 1 {
                                "it"
                            } else {
                                "each"
                            },
                            outcome.kept[0].1
                        ))
                    }
                })),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(
                    "Finalising stopped unexpectedly; \"Finish removing\" tries again.".into(),
                )),
            };
            if let Some(result) = finished {
                self.notice = Some((repair_key(&path), result));
                self.finalising = None;
                self.loading = None;
                self.ensure_fresh(context, true);
            }
        }
        if let Some(receiver) = &self.loading {
            match receiver.try_recv() {
                Ok(records) => {
                    self.records = records;
                    self.loading = None;
                    self.loaded_at = Some(Instant::now());
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.loading = None,
            }
        }
    }

    pub(super) fn ensure_fresh(&mut self, context: &egui::Context, force: bool) {
        let stale = self
            .loaded_at
            .is_none_or(|loaded| loaded.elapsed() > REFRESH_AFTER);
        if self.loading.is_some()
            || self.undoing.is_some()
            || self.finalising.is_some()
            || !(force || stale)
        {
            return;
        }
        let Some(dir) = self.dir() else { return };
        let (sender, receiver) = mpsc::channel();
        self.loading = Some(receiver);
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(link_repair_records(&dir));
            context.request_repaint();
        });
    }

    pub(super) fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    #[cfg(test)]
    pub(super) fn for_dir(dir: PathBuf) -> Self {
        Self {
            test_dir: Some(dir),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn records(&self) -> &[LinkRepairRecord] {
        &self.records
    }

    #[cfg(test)]
    pub(super) fn notice_text(&self) -> Option<String> {
        match &self.notice {
            Some((_, Ok(text) | Err(text))) => Some(text.clone()),
            None => None,
        }
    }

    #[cfg(test)]
    pub(super) fn busy(&self) -> bool {
        self.undoing.is_some() || self.finalising.is_some() || self.loading.is_some()
    }

    pub(super) fn start_finalise(&mut self, path: PathBuf, context: &egui::Context) {
        self.confirm_finalise = None;
        self.notice = None;
        let (sender, receiver) = mpsc::channel();
        self.finalising = Some((path.clone(), receiver));
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let result =
                std::panic::catch_unwind(|| finalise_link_repair(&path)).unwrap_or_else(|_| {
                    Err("Finalising stopped unexpectedly; \"Finish removing\" tries again.".into())
                });
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(super) fn start_undo(&mut self, path: PathBuf, context: &egui::Context) {
        self.confirm = None;
        self.confirm_finalise = None;
        self.notice = None;
        let (sender, receiver) = mpsc::channel();
        self.undoing = Some((path.clone(), receiver));
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let result = std::panic::catch_unwind(|| {
                undo_link_repair(&path, &mut |_, _| {}).map(|receipt| receipt.changed)
            })
            .unwrap_or_else(|_| Err("Undo stopped unexpectedly; it can be tried again.".into()));
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    /// Paints the section (nothing when there is nothing to show).
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        if self.is_empty() {
            return;
        }
        ui.add_space(8.0);
        let busy = self.undoing.is_some() || self.finalising.is_some();
        ui.horizontal_wrapped(|ui| {
            ui.heading("Link repairs");
            if busy || self.is_loading() {
                ui.spinner();
            }
        });
        ui.label(
            "Broken links repaired from Library files check. Undo puts every link of a repair \
             back exactly as it was; no game file was ever changed. The same Undo is on the \
             Repair links screen, and a repair can be undone only once. Until you finalise a \
             repair, EmuWiz keeps each original broken link (hidden, beside the repaired link) \
             so Undo can put it back; nothing removes them for you.",
        );
        let mut ask = None;
        let mut keep = false;
        let mut go = None;
        let mut ask_finalise = None;
        let mut go_finalise = None;
        for record in &self.records {
            let key = record.path.clone();
            ui.push_id(("link-repair", &key), |ui| {
                crate::ui::components::card(ui, |ui| {
                    let receipt = &record.receipt;
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(format!(
                            "Links repaired · {} link{}",
                            receipt.changed,
                            if receipt.changed == 1 { "" } else { "s" }
                        ));
                        ui.label(if receipt.stopped {
                            "Stopped part-way"
                        } else if receipt.unfinished {
                            "Interrupted part-way"
                        } else {
                            "Completed"
                        });
                        ui.label(if record.can_undo() {
                            "Undo available"
                        } else if record.cleanup_pending {
                            "Finalised · Undo no longer available · some original links remain"
                        } else if record.finalised {
                            "Finalised · Undo no longer available"
                        } else {
                            "Already undone"
                        });
                    });
                    ui.label(format_time(record.started_unix));
                    match &self.notice {
                        Some((repair, Ok(said))) if *repair == repair_key(&key) => {
                            ui.label(said);
                        }
                        Some((repair, Err(why))) if *repair == repair_key(&key) => {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                if record.finalised {
                                    why.clone()
                                } else {
                                    format!("Not undone: {why}")
                                },
                            );
                        }
                        _ => {}
                    }
                    ui.collapsing("Details", |ui| {
                        ui.monospace(record.path.display().to_string());
                    });
                    if record.cleanup_pending {
                        // Undo is already gone: this only finishes removing the
                        // original links that were left. Nothing new is decided.
                        if ui
                            .add_enabled(!busy, egui::Button::new("Finish removing"))
                            .on_hover_text(
                                "Try again to remove the original links EmuWiz kept for Undo that \
                                 are still there. Undo stays gone.",
                            )
                            .clicked()
                        {
                            go_finalise = Some(key.clone());
                        }
                    }
                    if record.can_undo() {
                        if self.confirm.as_ref() == Some(&key) {
                            ui.label("Put every link of this repair back exactly as it was?");
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(!busy, egui::Button::new("Yes, undo it"))
                                    .clicked()
                                {
                                    go = Some(key.clone());
                                }
                                if ui.button("Keep the repair").clicked() {
                                    keep = true;
                                }
                            });
                        } else if self.confirm_finalise.as_ref() == Some(&key) {
                            ui.label(
                                "Finalise this repair? This permanently removes the ability \
                                 to undo it. The original broken links EmuWiz kept for Undo \
                                 are deleted. The repaired links and every game file stay as \
                                 they are.",
                            );
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        !busy,
                                        egui::Button::new("Yes, finalise (cannot be undone)"),
                                    )
                                    .clicked()
                                {
                                    go_finalise = Some(key.clone());
                                }
                                if ui.button("Keep Undo available").clicked() {
                                    keep = true;
                                }
                            });
                        } else {
                            ui.horizontal(|ui| {
                                if ui.add_enabled(!busy, egui::Button::new("Undo…")).clicked() {
                                    ask = Some(key.clone());
                                }
                                if record.can_finalise()
                                    && ui
                                        .add_enabled(!busy, egui::Button::new("Finalise…"))
                                        .on_hover_text(
                                            "Stop keeping this repair undoable: removes the \
                                             original links kept for Undo",
                                        )
                                        .clicked()
                                {
                                    ask_finalise = Some(key.clone());
                                }
                            });
                        }
                    }
                });
            });
        }
        if keep {
            self.confirm = None;
            self.confirm_finalise = None;
        }
        if let Some(path) = ask_finalise {
            self.confirm = None;
            self.confirm_finalise = Some(path);
        }
        if let Some(path) = go_finalise {
            self.start_finalise(path, ui.ctx());
        }
        if let Some(path) = ask {
            self.confirm_finalise = None;
            self.confirm = Some(path);
        }
        if let Some(path) = go {
            self.start_undo(path, ui.ctx());
        }
    }
}
