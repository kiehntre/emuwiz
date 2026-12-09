//! The Cheats Centre's "Known discoveries" section: a private, read-only list
//! of discoveries published by others that nobody here has tested. Shown and
//! searched only: nothing in it is turned on, installed or written anywhere.
//! The list is the person's own file (auto-read from `known-discoveries/
//! index.json` in the EmuWiz data folder, or chosen by hand for the session).
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::patch_manager::{
    KnownDiscoveries, KnownDiscovery, NOT_TESTED_LABEL, load_known_discoveries,
};
use eframe::egui;

use super::library::Game;
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

/// The most rows listed for one game or one search.
const MAX_ROWS: usize = 30;

type Loaded = Result<Arc<KnownDiscoveries>, String>;

enum Load {
    NotAsked,
    Loading(Receiver<Option<(PathBuf, Loaded)>>),
    Ready(Arc<KnownDiscoveries>, PathBuf),
    Failed(String),
    /// Nothing was found in the data folder; waiting for a chosen file.
    Absent,
}

pub(super) struct KnownView {
    load: Load,
    query: String,
    /// Search results, recomputed only when the query or the list changes.
    found: Vec<KnownDiscovery>,
    found_for: Option<String>,
    /// Entries for the picked game, recomputed only when the game changes.
    for_game: Vec<KnownDiscovery>,
    for_game_key: Option<(String, String)>,
}

impl Default for KnownView {
    fn default() -> Self {
        Self {
            load: Load::NotAsked,
            query: String::new(),
            found: Vec::new(),
            found_for: None,
            for_game: Vec::new(),
            for_game_key: None,
        }
    }
}

impl std::fmt::Debug for KnownView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("KnownView")
    }
}

fn start_load(ctx: &egui::Context, chosen: Option<PathBuf>) -> Load {
    let (sender, receiver) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let path = chosen.or_else(|| {
            archivefs_core::app_dirs::data_path("known-discoveries")
                .ok()
                .map(|folder| folder.join("index.json"))
                .filter(|path| std::fs::symlink_metadata(path).is_ok())
        });
        let answer = path.map(|path| {
            let loaded = load_known_discoveries(&path)
                .map(Arc::new)
                .map_err(|error| error.to_string());
            (path, loaded)
        });
        let _ = sender.send(answer);
        ctx.request_repaint();
    });
    Load::Loading(receiver)
}

impl KnownView {
    fn poll(&mut self, ctx: &egui::Context) {
        if matches!(self.load, Load::NotAsked) {
            self.load = start_load(ctx, None);
        }
        let Load::Loading(receiver) = &self.load else {
            return;
        };
        match receiver.try_recv() {
            Ok(Some((path, Ok(list)))) => {
                self.load = Load::Ready(list, path);
                self.found_for = None;
                self.for_game_key = None;
            }
            Ok(Some((_, Err(message)))) => self.load = Load::Failed(message),
            Ok(None) => self.load = Load::Absent,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100))
            }
            Err(TryRecvError::Disconnected) => {
                self.load = Load::Failed("reading was interrupted".to_string())
            }
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, game: Option<&Game>) {
        self.poll(ui.ctx());
        kit::section_title(ui, "4 · Known discoveries (not tested)");
        ui.label(
            egui::RichText::new(
                "Published by others and not tested here. Nothing on this list is turned on or \
                 installed by EmuWiz: copy a code and try it yourself, with your saves backed up.",
            )
            .size(kit::BODY)
            .color(ui.visuals().warn_fg_color),
        );
        ui.add_space(6.0);
        let mut choose = false;
        match &self.load {
            Load::NotAsked | Load::Loading(_) => {
                ui.label(egui::RichText::new("Reading your discoveries list…").size(kit::BODY));
            }
            Load::Absent => {
                ui.label(
                    egui::RichText::new(
                        "No discoveries list is loaded. Choose your own list file (read in place, \
                         never copied), or put it at known-discoveries/index.json in the EmuWiz \
                         data folder.",
                    )
                    .size(kit::BODY),
                );
                choose = kit::secondary_button(ui, "Choose discoveries file…").clicked();
            }
            Load::Failed(message) => {
                ui.label(
                    egui::RichText::new(format!("That file could not be used: {message}"))
                        .size(kit::BODY)
                        .color(ui.visuals().error_fg_color),
                );
                choose = kit::secondary_button(ui, "Choose another file…").clicked();
            }
            Load::Ready(list, _) => {
                let list = list.clone();
                ui.horizontal_wrapped(|ui| {
                    kit::status_chip(ui, NOT_TESTED_LABEL, Chip::Attention);
                    ui.label(
                        egui::RichText::new(format!("{} entries in your list", list.len()))
                            .size(kit::SMALL),
                    );
                    choose = kit::secondary_button(ui, "Choose another file…").clicked();
                });
                self.show_list(ui, &list, game);
            }
        }
        if choose
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Discoveries list", &["json"])
                .pick_file()
        {
            self.load = start_load(ui.ctx(), Some(path));
        }
    }

    fn show_list(&mut self, ui: &mut egui::Ui, list: &Arc<KnownDiscoveries>, game: Option<&Game>) {
        if let Some(game) = game {
            let key = (game.platform.clone(), game.title.clone());
            if self.for_game_key.as_ref() != Some(&key) {
                self.for_game = list
                    .for_game(&game.platform, &game.title)
                    .into_iter()
                    .take(MAX_ROWS)
                    .cloned()
                    .collect();
                self.for_game_key = Some(key);
            }
            kit::section_title(ui, "Known for this game's name");
            if self.for_game.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "Nothing in your list has this exact system and game name. Other regions \
                         and revisions are never matched.",
                    )
                    .size(kit::BODY),
                );
            } else {
                ui.label(
                    egui::RichText::new(
                        "Matched by system and game name only: no file was compared, so check it is \
                         the same version of the game.",
                    )
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
                );
                for entry in &self.for_game {
                    row(ui, entry);
                }
            }
        }
        kit::section_title(ui, "Search every known discovery");
        ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Game, system or kind (for example: ristar debug)…")
                .font(egui::FontId::proportional(kit::BODY))
                .desired_width(f32::INFINITY),
        );
        ui.add_space(kit::GAP);
        let query = self.query.trim().to_string();
        if query.is_empty() {
            self.found.clear();
            self.found_for = None;
            return;
        }
        if self.found_for.as_deref() != Some(query.as_str()) {
            self.found = list.search(&query, MAX_ROWS).into_iter().cloned().collect();
            self.found_for = Some(query);
        }
        if self.found.is_empty() {
            ui.label(egui::RichText::new("No known discovery matches.").size(kit::BODY));
        }
        for entry in &self.found {
            row(ui, entry);
        }
    }
}

fn row(ui: &mut egui::Ui, entry: &KnownDiscovery) {
    kit::card_frame(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(&entry.title)
                    .size(kit::H3)
                    .strong()
                    .color(blue::PRIMARY_TEXT),
            );
            kit::status_chip(ui, NOT_TESTED_LABEL, Chip::Attention);
        });
        ui.label(
            egui::RichText::new(format!(
                "{} · {} · {}",
                entry.game,
                entry.system,
                entry.category.replace('_', " ")
            ))
            .size(kit::SMALL)
            .color(blue::SECONDARY_TEXT),
        );
        match entry.code() {
            Some(code) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(code).monospace().size(kit::BODY));
                    if kit::secondary_button(ui, "Copy").clicked() {
                        ui.ctx().copy_text(code.to_string());
                    }
                });
            }
            None => {
                ui.label(egui::RichText::new("A note only: no code to copy.").size(kit::SMALL));
            }
        }
    });
    ui.add_space(6.0);
}
