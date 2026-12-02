//! How a computer game takes its keys and shows its picture, on its Launch
//! page. What is chosen is kept with the game's private copy and is set up in
//! RetroArch for that copy alone when it is played.

use super::{App, library::Game};
use crate::ui::theme;
use archivefs_core::launch::computer_play::{
    CHANGING_DISKS, Choice, Controls, FileState, Play, applies, has_80_columns,
};
use archivefs_core::save_snapshots::kept_copies::{self, Folders};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

#[derive(Default)]
pub(super) struct State {
    shown: Option<PathBuf>,
    doing: Option<(PathBuf, Receiver<Result<Play, String>>)>,
    play: Option<Result<Play, String>>,
}

/// Reads what the game is played with, after keeping `choice` if there is one.
/// On a thread: the disk may be on a drive that is slow to answer.
fn start(state: &mut State, context: &egui::Context, game: &Path, choice: Option<Choice>) {
    let (sender, receiver) = channel();
    let (path, context) = (game.to_path_buf(), context.clone());
    let started = std::thread::Builder::new()
        .name("computer-play".into())
        .spawn(move || {
            let play = Folders::in_use().and_then(|folders| {
                if let Some(choice) = choice {
                    kept_copies::choose_play(&folders, &path, choice)?;
                }
                kept_copies::play_of(&folders, &path)
            });
            drop(sender.send(play));
            context.request_repaint();
        });
    // A thread that could not start leaves the receiver disconnected.
    drop(started);
    state.doing = Some((game.to_path_buf(), receiver));
}

pub(super) fn show(app: &mut App, ui: &mut egui::Ui, game: &Game) {
    let path = game.archive.absolute_path.clone();
    if cfg!(test) || !applies(&game.platform, &path) {
        return;
    }
    let state = &mut *app.saves_states.play;
    if let Some((of, receiver)) = &state.doing {
        let done = match receiver.try_recv() {
            Ok(play) => Some(play),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("the step did not finish".into())),
        };
        if let Some(play) = done {
            state.play = (*of == path).then_some(play);
            state.doing = None;
        }
    }
    if state.shown.as_ref() != Some(&path) && state.doing.is_none() {
        state.shown = Some(path.clone());
        state.play = None;
        start(state, ui.ctx(), &path, None);
    }
    if state.shown.as_ref() != Some(&path) {
        return;
    }
    let mut again = false;
    let chosen = egui::Frame::group(ui.style())
        .show(ui, |ui| match &state.play {
            None => {
                ui.weak("Checking how this game is played…");
                None
            }
            Some(Err(error)) => {
                ui.colored_label(
                    theme::warning(ui),
                    format!("How this game is played could not be read or kept: {error}"),
                );
                again = ui.button("Try again").clicked();
                None
            }
            Some(Ok(play)) => {
                ui.add_enabled_ui(state.doing.is_none(), |ui| {
                    choices(ui, play, has_80_columns(&game.platform))
                })
                .inner
            }
        })
        .inner;
    ui.add_space(theme::SPACE_SM);
    if again {
        state.shown = None;
    }
    if let Some(choice) = chosen {
        start(state, ui.ctx(), &path, Some(choice));
    }
}

fn choices(ui: &mut egui::Ui, play: &Play, screens: bool) -> Option<Choice> {
    let mut choice = play.choice;
    match &play.known {
        Some((name, _)) => {
            ui.strong(format!("EmuWiz knows this game: {name}"));
            ui.label("Played in RetroArch, it is set up by itself, for this game alone. You can choose otherwise here.");
        }
        None if play.controls().is_none() => {
            ui.strong("How do you play this game?");
            ui.label("EmuWiz does not know. Your choice is remembered for this game alone; until you choose, RetroArch's own settings are used.");
        }
        None => {
            ui.strong("How this game is played");
        }
    }
    let unset = match play.known {
        Some(_) => "EmuWiz's choice",
        None => "RetroArch's settings",
    };
    ui.horizontal_wrapped(|ui| {
        ui.label("Controls:");
        ui.radio_value(&mut choice.controls, None, unset);
        ui.radio_value(&mut choice.controls, Some(Controls::Keyboard), "Keyboard");
        ui.radio_value(&mut choice.controls, Some(Controls::Joystick), "Joystick");
    });
    if screens {
        ui.horizontal_wrapped(|ui| {
            ui.label("Screen:");
            ui.radio_value(&mut choice.columns_80, None, unset);
            ui.radio_value(&mut choice.columns_80, Some(false), "40 columns");
            ui.radio_value(&mut choice.columns_80, Some(true), "80 columns");
        });
    }
    let mut shown = play.clone();
    shown.choice = choice;
    ui.weak(match shown.controls() {
        Some(Controls::Keyboard) => "Every key goes to the game. RetroArch's Game Focus key (Scroll Lock unless you changed it) gives RetroArch its keys back, for its menu, changing disks or quitting. Closing the menu, or inserting a disk there, returns you to typing.",
        _ => "A controller, or the keys RetroArch uses as one, is the joystick. Some other keys are RetroArch's own commands. Its Game Focus key (Scroll Lock unless you changed it) switches to typing while you play.",
    });
    ui.colored_label(theme::warning(ui), CHANGING_DISKS);
    if let Some(when) = play.changing_disks {
        ui.colored_label(theme::warning(ui), when);
    }
    ui.weak("This also applies when the private copy is started in RetroArch itself. The Cheat Finder and launches with cheats do not use it.");
    for (path, state) in &play.made {
        let path = path.display();
        let screen = path.to_string().ends_with(".opt");
        ui.weak(match (screen, state) {
            (_, FileState::Gone) => continue,
            (true, _) => format!("The screen is kept in {path}. That file stays: RetroArch keeps this game's other options in it too."),
            (false, FileState::AsMade) => format!("Set up by {path}. Choosing Joystick takes it away at the next launch."),
            (false, FileState::Changed) => format!("{path} has been changed since EmuWiz made it, so it is left as it is."),
        });
    }
    (choice != play.choice).then_some(choice)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(play: &Play, screens: bool) -> String {
        let context = egui::Context::default();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                assert_eq!(choices(ui, play, screens), None, "nothing was clicked");
            });
        });
        fn add(shape: &egui::Shape, found: &mut String) {
            match shape {
                egui::Shape::Text(text) => found.push_str(text.galley.text()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| add(s, found)),
                _ => {}
            }
        }
        let mut found = String::new();
        for shape in &output.shapes {
            add(&shape.shape, &mut found);
        }
        found
    }

    #[test]
    fn an_unknown_game_is_asked_about_and_a_known_one_is_not() {
        let unknown = texts(&Play::default(), false);
        assert!(unknown.contains("How do you play this game?"));
        assert!(!unknown.contains("Screen:"));
        assert!(unknown.contains("Change disks only when the game asks"));
        assert!(!unknown.contains("Trinity"));
        let choice = Choice {
            controls: Some(Controls::Keyboard),
            columns_80: Some(true),
        };
        let known = Play {
            choice: Choice::default(),
            known: Some(("Trinity (C128)", choice)),
            changing_disks: Some("Trinity: wait for Side 2."),
            made: vec![
                ("/ra/1.cfg".into(), FileState::Changed),
                ("/ra/1.opt".into(), FileState::Changed),
            ],
        };
        let known = texts(&known, true);
        assert!(known.contains("EmuWiz knows this game: Trinity (C128)"));
        assert!(known.contains("80 columns") && known.contains("Every key goes to the game"));
        assert!(known.contains("Change disks only when the game asks"));
        assert!(known.contains("Trinity: wait for Side 2."));
        assert!(known.contains("/ra/1.cfg has been changed") && known.contains("stays"));
        let chosen = Play {
            choice,
            ..Play::default()
        };
        assert!(!texts(&chosen, false).contains("How do you play"));
    }
}
