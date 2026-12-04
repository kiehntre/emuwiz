//! Blue Settings: the play-history switch and "Clear play history".
//!
//! Play history is the save-continuity session journal
//! ([`archivefs_core::save_continuity::play_history`]): kept on this
//! computer only, on by default. This section only switches it and clears
//! it; listing it belongs to History and Home. Counting and clearing read
//! the folder, so they run on a thread of their own, never during paint.
//! Clearing asks first and says how many entries go. Neither the switch nor
//! clearing touches what save protection needs: the core always keeps it.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use archivefs_core::save_continuity::play_history::{ClearOutcome, HistorySummary, PlayHistory};
use eframe::egui;

use crate::ui::theme;

enum Reply {
    Summary(HistorySummary),
    Cleared(Result<ClearOutcome, String>),
}

#[derive(Default)]
pub(super) struct State {
    /// The save-continuity folder. Tests set their own; Blue's own tests
    /// never reach the person's real folder.
    root: Option<Result<PathBuf, String>>,
    enabled: Option<bool>,
    summary: Option<HistorySummary>,
    pending: Option<Receiver<Reply>>,
    confirming: bool,
    message: Option<String>,
    /// The egui pass this section was last drawn in: a gap means Settings
    /// was left and opened again, and the counts are read afresh.
    last_pass: Option<u64>,
}

impl State {
    #[cfg(test)]
    fn at(root: PathBuf) -> Self {
        Self {
            root: Some(Ok(root)),
            ..Self::default()
        }
    }

    fn history(&mut self) -> Result<PlayHistory, String> {
        let root = self.root.get_or_insert_with(|| {
            if cfg!(test) {
                return Err("Play history is not available here.".to_string());
            }
            archivefs_core::save_continuity::default_root().map_err(|error| error.to_string())
        });
        root.clone().map(PlayHistory::at)
    }

    fn run(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce(PlayHistory) -> Reply + Send + 'static,
    ) {
        let Ok(history) = self.history() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        let started = std::thread::Builder::new()
            .name("play-history".into())
            .spawn(move || {
                drop(sender.send(work(history)));
                ctx.request_repaint();
            });
        if started.is_ok() {
            self.pending = Some(receiver);
        } else {
            self.message = Some("The step could not be started.".into());
        }
    }

    fn poll(&mut self) {
        let Some(receiver) = &self.pending else {
            return;
        };
        let reply = match receiver.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(reply) => reply,
            Err(TryRecvError::Disconnected) => {
                Reply::Cleared(Err("The step did not finish.".to_string()))
            }
        };
        self.pending = None;
        match reply {
            Reply::Summary(summary) => self.summary = Some(summary),
            Reply::Cleared(outcome) => {
                self.summary = None;
                self.message = Some(match outcome {
                    Ok(outcome) => cleared_words(&outcome),
                    Err(error) => format!("Play history was not cleared: {error}"),
                });
            }
        }
    }

    fn set_recording(&mut self, on: bool) {
        match self.history().and_then(|history| {
            history.set_enabled(on).map_err(|error| error.to_string())?;
            Ok(history.is_enabled())
        }) {
            Ok(now) => {
                self.enabled = Some(now);
                self.message = None;
                // What counts as history can change with the switch.
                self.summary = None;
            }
            Err(error) => {
                self.enabled = None;
                self.message = Some(format!("The setting was not changed: {error}"));
            }
        }
    }

    fn start_clear(&mut self, ctx: &egui::Context) {
        self.confirming = false;
        self.run(ctx, |history| {
            Reply::Cleared(history.clear().map_err(|error| error.to_string()))
        });
    }

    #[cfg(test)]
    fn wait(&mut self) {
        while self.pending.is_some() {
            std::thread::sleep(Duration::from_millis(5));
            self.poll();
        }
    }
}

fn entries(count: usize) -> String {
    if count == 1 {
        "1 entry".to_string()
    } else {
        format!("{count} entries")
    }
}

/// Said wherever switching and clearing are explained.
const SAVE_SAFETY_KEPT: &str = "Save protection and crash detection keep working either way: the last session of each emulator is always kept. The Save Continuity page lists it by emulator and outcome, without the game.";

fn cleared_words(outcome: &ClearOutcome) -> String {
    let mut words = format!("Removed {} of play history.", entries(outcome.removed));
    if outcome.kept_open > 0 {
        words.push_str(&format!(
            " Kept {} for a game that is still running.",
            entries(outcome.kept_open)
        ));
    }
    if outcome.kept_for_save_safety > 0 {
        words.push_str(
            " The last session of each emulator is kept, not shown, for save protection.",
        );
    }
    if outcome.failed > 0 {
        words.push_str(&format!(
            " {} could not be removed.",
            entries(outcome.failed)
        ));
    }
    words
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut State) {
    ui.separator();
    ui.label(theme::card_title("Play history"));
    let history = match state.history() {
        Ok(history) => history,
        Err(error) => {
            ui.weak(error);
            return;
        }
    };
    state.poll();
    let pass = ui.ctx().cumulative_pass_nr();
    if state.last_pass.is_none_or(|last| pass > last + 1) {
        // Opened (again): sessions may have ended, or the switch changed,
        // since the counts were read.
        state.summary = None;
        state.enabled = None;
    }
    state.last_pass = Some(pass);
    let mut on = *state.enabled.get_or_insert_with(|| history.is_enabled());
    if ui
        .checkbox(&mut on, "Record which games I play, and when")
        .on_hover_text("Kept on this computer only. Nothing is sent anywhere.")
        .changed()
    {
        state.set_recording(on);
    }
    ui.weak(if state.enabled == Some(false) {
        "Off: nothing is shown, and no history is kept of games you start now. What was recorded before stays until you clear it."
    } else {
        "Each game you start from EmuWiz is noted with its emulator, when it started and how it ended. Kept on this computer only."
    });
    ui.weak(SAVE_SAFETY_KEPT);
    if state.summary.is_none() && state.pending.is_none() {
        state.run(ui.ctx(), |history| Reply::Summary(history.summary()));
    }
    let clearable = state.summary.map(|summary| summary.clearable);
    ui.horizontal_wrapped(|ui| {
        match clearable {
            Some(count) => ui.label(format!("{} recorded.", entries(count))),
            None => ui.weak("Counting…"),
        };
        let can_clear = clearable.is_some_and(|count| count > 0)
            && state.pending.is_none()
            && !state.confirming;
        if ui
            .add_enabled(can_clear, egui::Button::new("Clear play history…"))
            .clicked()
        {
            state.confirming = true;
            state.message = None;
        }
    });
    if state.confirming {
        let count = clearable.unwrap_or(0);
        ui.colored_label(
            theme::warning(ui),
            format!(
                "Remove {} of play history? Games, saves and settings are not touched, and save protection keeps what it needs. This cannot be undone.",
                entries(count)
            ),
        );
        ui.horizontal(|ui| {
            if ui.button(format!("Remove {}", entries(count))).clicked() {
                state.start_clear(ui.ctx());
            }
            if ui.button("Cancel").clicked() {
                state.confirming = false;
            }
        });
    }
    if state.pending.is_some() {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    if let Some(message) = &state.message {
        ui.label(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::save_continuity::session::{SessionGame, SessionJournal, SessionLaunch};

    fn draw(context: &egui::Context, state: &mut State) {
        // Blue's text styles, as the app installs them at start.
        theme::apply(context);
        let _ = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, state));
        });
    }

    #[test]
    fn switch_and_clear_work_on_the_given_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let journal = SessionJournal::open(dir.path(), "dev").unwrap();
        for _ in 0..2 {
            let record = journal
                .request(SessionGame::default(), SessionLaunch::default(), Vec::new())
                .unwrap();
            journal
                .mark_never_started(&record.session_id, "test")
                .unwrap();
        }
        let context = egui::Context::default();
        let mut state = State::at(dir.path().to_path_buf());
        draw(&context, &mut state);
        state.wait();
        assert_eq!(state.enabled, Some(true));
        assert_eq!(state.summary.map(|summary| summary.clearable), Some(2));

        state.set_recording(false);
        assert_eq!(state.enabled, Some(false));
        assert!(!PlayHistory::at(dir.path()).is_enabled());

        state.confirming = true;
        draw(&context, &mut state);
        state.start_clear(&context);
        state.wait();
        assert_eq!(
            state.message.as_deref(),
            Some("Removed 2 entries of play history.")
        );
        assert!(PlayHistory::at(dir.path()).recent(10).is_empty());
        // While off, a launch is still recorded for save protection.
        let record = journal
            .request(SessionGame::default(), SessionLaunch::default(), Vec::new())
            .unwrap();
        assert_eq!(
            journal.get(&record.session_id).unwrap().session_id,
            record.session_id
        );
        // Clearing keeps the switch as it was.
        assert!(!PlayHistory::at(dir.path()).is_enabled());
        state.set_recording(true);
        assert!(PlayHistory::at(dir.path()).is_enabled());
        draw(&context, &mut state);
        state.wait();
        assert_eq!(state.summary.map(|summary| summary.clearable), Some(0));
    }

    #[test]
    fn the_counts_are_read_again_each_time_settings_is_opened_and_after_clearing() {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut state = State::at(dir.path().to_path_buf());
        // Opened before anything was recorded.
        draw(&context, &mut state);
        state.wait();
        assert_eq!(state.summary.map(|summary| summary.clearable), Some(0));
        // Elsewhere in Blue, a session ends.
        let journal = SessionJournal::open(dir.path(), "dev").unwrap();
        let record = journal
            .request(SessionGame::default(), SessionLaunch::default(), Vec::new())
            .unwrap();
        journal
            .mark_never_started(&record.session_id, "test")
            .unwrap();
        let _ = context.run(egui::RawInput::default(), |_| {});
        // Settings opened again: counted afresh, so Clear is offered.
        draw(&context, &mut state);
        state.wait();
        assert_eq!(state.summary.map(|summary| summary.clearable), Some(1));
        draw(&context, &mut state);
        state.start_clear(&context);
        state.wait();
        assert_eq!(
            state.message.as_deref(),
            Some("Removed 1 entry of play history.")
        );
        // After clearing, the count is read again.
        draw(&context, &mut state);
        state.wait();
        assert_eq!(state.summary.map(|summary| summary.clearable), Some(0));
    }

    #[test]
    fn blue_tests_never_reach_the_real_folder() {
        let mut state = State::default();
        assert!(state.history().is_err());
        draw(&egui::Context::default(), &mut state);
        assert!(state.pending.is_none());
    }
}
