//! Play stops to ask which save to use when the save beside the game moved on
//! since EmuWiz copied it in (Snes9x started on its own). Nothing is chosen
//! or overwritten without the person; without a conflict Play is unchanged.
//!
//! The check runs off the drawing thread once per press. The question is an
//! `egui::Modal` (the pad shell keeps controller focus inside it) drawn from
//! `poll` on whatever page is open. The answers are the Launch page's own:
//! [`use_outside_save`] keeps EmuWiz's save first (restored, with Undo, from
//! the Saves page), [`keep_emuwiz_save`] copies nothing. After either, the waiting Play
//! goes on and the game starts; Cancel drops the Play.

use super::*;
use archivefs_core::launch::snes9x_saves::{
    OutsideChange, Snes9xSaveRoots, keep_emuwiz_save, outside_save_change, use_outside_save,
};

/// A Play waiting for the person's answer.
pub(super) struct SaveChoice {
    game_id: i64,
    asked: std::time::Instant,
    rom: PathBuf,
    key: String,
    change: OutsideChange,
    focused: bool,
    failure: Option<String>,
}

/// The press whose save check is running or answered.
pub(super) enum SaveCheck {
    Running(
        i64,
        std::time::Instant,
        std::sync::mpsc::Receiver<Option<OutsideChange>>,
    ),
    /// Nothing to ask (or answered) for this press: Play goes on.
    Clear(i64, std::time::Instant),
}

fn when(seconds: Option<i64>) -> String {
    seconds
        .map(archivefs_core::format_unix_timestamp_utc)
        .unwrap_or_else(|| "an unknown time".into())
}

impl NativeWorkflows {
    /// Whether Play may start `request` now for the press at `asked`. False
    /// while the save check runs or the question is open.
    pub(super) fn save_choice_clear(
        &mut self,
        context: &egui::Context,
        game_id: i64,
        asked: std::time::Instant,
        request: &launch_readiness_page::TypedLaunchRequest,
    ) -> bool {
        let Some((rom, key)) = request.kept_save() else {
            return true;
        };
        if self.save_choice.is_some() {
            return false;
        }
        match &self.save_check {
            Some(SaveCheck::Clear(game, at)) if *game == game_id && *at == asked => return true,
            Some(SaveCheck::Running(game, at, receiver)) if *game == game_id && *at == asked => {
                match receiver.try_recv() {
                    Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                    Ok(Some(change)) => {
                        self.save_check = None;
                        self.save_choice = Some(SaveChoice {
                            game_id,
                            asked,
                            rom,
                            key,
                            change,
                            focused: false,
                            failure: None,
                        });
                        return false;
                    }
                    // Nothing to ask; a check that stopped asks nothing
                    // either, and the launch itself refuses a conflict.
                    Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.save_check = Some(SaveCheck::Clear(game_id, asked));
                        return true;
                    }
                }
            }
            _ => {}
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let change = Snes9xSaveRoots::from_environment()
                .ok()
                .and_then(|roots| outside_save_change(&rom, &key, &roots));
            let _ = sender.send(change);
            context.request_repaint();
        });
        self.save_check = Some(SaveCheck::Running(game_id, asked, receiver));
        false
    }

    /// Whether the last Play answer was "waiting for the save check or the
    /// question".
    pub(super) fn play_waits_for_save(&self) -> bool {
        self.pending_play.is_some()
            && (self.save_choice.is_some()
                || matches!(self.save_check, Some(SaveCheck::Running(..))))
    }

    /// Draws the question while one is open, on any page.
    pub(super) fn show_save_choice(&mut self, context: &egui::Context) {
        let Some(choice) = &mut self.save_choice else {
            return;
        };
        let outside_newer = match (
            choice.change.outside_modified_unix,
            choice.change.inside_modified_unix,
        ) {
            (Some(outside), Some(inside)) => Some(outside > inside),
            _ => None,
        };
        let newest = |newer: bool| if newer { "  (newest)" } else { "" };
        let mut answer = None;
        egui::Modal::new(egui::Id::new("blue_save_choice")).show(context, |ui| {
            ui.set_max_width(560.0);
            ui.heading("Which save should this game use?");
            ui.label(
                "The save beside the game file changed after EmuWiz copied it, so the two saves differ. EmuWiz will not choose for you.",
            );
            ui.add_space(6.0);
            ui.label(format!(
                "Beside the game: changed {}{}",
                when(choice.change.outside_modified_unix),
                newest(outside_newer == Some(true))
            ));
            ui.label(format!(
                "EmuWiz's save: changed {}{}",
                when(choice.change.inside_modified_unix),
                newest(outside_newer == Some(false))
            ));
            ui.add_space(8.0);
            let use_outside = ui.button("Use the save beside the game");
            ui.small("EmuWiz's save is kept first; you can put it back from the Saves page.");
            let keep = ui.button("Keep EmuWiz's save");
            ui.small("Nothing is copied. You are asked again only if the save beside the game changes again.");
            let cancel = ui.button("Cancel");
            if !choice.focused {
                use_outside.request_focus();
                choice.focused = true;
            }
            if let Some(failure) = &choice.failure {
                ui.colored_label(ui.visuals().warn_fg_color, failure);
            }
            if use_outside.clicked() {
                answer = Some(0);
            } else if keep.clicked() {
                answer = Some(1);
            } else if cancel.clicked() {
                answer = Some(2);
            }
        });
        let Some(answer) = answer else { return };
        let roots = Snes9xSaveRoots::from_environment();
        let result = match answer {
            0 => roots
                .and_then(|roots| use_outside_save(&choice.rom, &choice.key, &roots).map(|_| ())),
            1 => roots.and_then(|roots| keep_emuwiz_save(&choice.rom, &choice.key, &roots)),
            _ => {
                self.save_choice = None;
                self.save_check = None;
                self.pending_play = None;
                self.pending_on_card = false;
                self.play_asked = None;
                return;
            }
        };
        match result {
            Ok(()) => {
                // The waiting Play goes on with this press and starts.
                let (game, asked) = (choice.game_id, choice.asked);
                self.save_choice = None;
                self.save_check = Some(SaveCheck::Clear(game, asked));
                context.request_repaint();
            }
            Err(failure) => {
                choice.failure = Some(format!("{failure} Nothing was started."));
            }
        }
    }
}
