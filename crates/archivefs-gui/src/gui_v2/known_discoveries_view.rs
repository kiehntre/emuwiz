//! The Cheats Centre's "Known discoveries" section: a private, read-only list
//! of discoveries published by others that nobody here has tested. Shown and
//! searched only: nothing in it is turned on, installed or written anywhere.
//! The list is the person's own file (auto-read from `known-discoveries/
//! index.json` in the EmuWiz data folder, or chosen by hand for the session).
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::patch_manager::{
    KnownDiscoveries, KnownDiscovery, KnownFit, KnownTier, load_known_discoveries,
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
    Ready(Arc<KnownDiscoveries>),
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
    for_game: Vec<(KnownDiscovery, KnownFit)>,
    /// Same-title entries not confirmed for this exact file, left to the Museum.
    other_version: usize,
    for_game_key: Option<(String, String, Option<String>)>,
}

impl Default for KnownView {
    fn default() -> Self {
        Self {
            load: Load::NotAsked,
            query: String::new(),
            found: Vec::new(),
            found_for: None,
            for_game: Vec::new(),
            other_version: 0,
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
            Ok(Some((_, Ok(list)))) => {
                self.load = Load::Ready(list);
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
        kit::section_title(ui, "4 · Known discoveries");
        ui.label(
            egui::RichText::new(
                "Hidden developer features, menus, passwords and codes. Each entry says how far it is \
                 established: Verified (tested), Research finding, Unresolved lead, or Known, not \
                 tested. Nothing here is turned on or installed by EmuWiz: read it, copy it and try \
                 it yourself, with your saves backed up.",
            )
            .size(kit::BODY)
            .color(blue::SECONDARY_TEXT),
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
            Load::Ready(list) => {
                let list = list.clone();
                ui.horizontal_wrapped(|ui| {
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
            let file_sha1 = game_sha1(game);
            let key = (game.platform.clone(), game.title.clone(), file_sha1.clone());
            if self.for_game_key.as_ref() != Some(&key) {
                let mut kept = Vec::new();
                let mut elsewhere = 0;
                for entry in list.for_game(&game.platform, &game.title) {
                    // Only an entry made for this exact file is offered here;
                    // everything else is for the Museum.
                    if entry.fit(file_sha1.as_deref()) == KnownFit::Exact {
                        if kept.len() < MAX_ROWS {
                            kept.push((entry.clone(), KnownFit::Exact));
                        }
                    } else {
                        elsewhere += 1;
                    }
                }
                kept.sort_by_key(|(entry, _)| entry.tier());
                self.for_game = kept;
                self.other_version = elsewhere;
                self.for_game_key = Some(key);
            }
            kit::section_title(ui, "Known for this game");
            if self.for_game.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "Nothing in your list is confirmed for this exact file (matched by its \
                         complete SHA-1). Other regions and revisions are never matched.",
                    )
                    .size(kit::BODY),
                );
            } else {
                for (entry, fit) in &self.for_game {
                    row(ui, entry, Some(*fit));
                }
            }
            if self.other_version > 0 {
                ui.label(
                    egui::RichText::new(format!(
                        "{} more entries with this title are in the ROSETTA Museum: they are for \
                         another version or are not confirmed for your file, so they are not \
                         offered as compatible.",
                        self.other_version
                    ))
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
                );
            }
        }
        kit::section_title(ui, "Search all discoveries");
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
            row(ui, entry, None);
        }
    }
}

/// The game's SHA-1 when a DAT match or a saved hash knows it.
fn game_sha1(game: &Game) -> Option<String> {
    [&game.dat_exact_hashes, &game.saved_hashes]
        .into_iter()
        .flatten()
        .find_map(|hashes| hashes.sha1.clone())
        .filter(|sha1| !sha1.trim().is_empty())
}

fn row(ui: &mut egui::Ui, entry: &KnownDiscovery, fit: Option<KnownFit>) {
    let tier = entry.tier().unwrap_or(KnownTier::KnownUntested);
    let chip = match tier {
        KnownTier::Verified => Chip::Good,
        KnownTier::ResearchNote => Chip::Neutral,
        KnownTier::Lead | KnownTier::KnownUntested => Chip::Attention,
    };
    kit::card_frame(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(&entry.title)
                    .size(kit::H3)
                    .strong()
                    .color(blue::PRIMARY_TEXT),
            );
            kit::status_chip(ui, tier.label(), chip);
            match fit {
                Some(KnownFit::Exact) => {
                    kit::status_chip(ui, "Matches your file exactly", Chip::Good);
                }
                Some(_) => {
                    kit::status_chip(
                        ui,
                        "Same title, not confirmed for your file",
                        Chip::Attention,
                    );
                }
                None => {}
            }
        });
        ui.label(
            egui::RichText::new(format!(
                "{} · {}{}",
                entry.game,
                entry.system,
                if entry.category.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", entry.category.replace('_', " "))
                }
            ))
            .size(kit::SMALL)
            .color(blue::SECONDARY_TEXT),
        );
        if !entry.revision.is_empty() || !entry.sha1.is_empty() {
            let short: String = entry.sha1.chars().take(8).collect();
            ui.label(
                egui::RichText::new(format!(
                    "Made for: {}{}{}. Check your copy is that exact version.",
                    entry.revision,
                    if entry.revision.is_empty() || short.is_empty() {
                        ""
                    } else {
                        " · "
                    },
                    if short.is_empty() {
                        String::new()
                    } else {
                        format!("sha1 {short}…")
                    },
                ))
                .size(kit::SMALL)
                .color(blue::SECONDARY_TEXT),
            );
        }
        if !entry.tested.is_empty() {
            ui.label(
                egui::RichText::new(format!("Tested: {}", entry.tested))
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        }
        if !entry.text.is_empty() {
            ui.label(egui::RichText::new(&entry.text).size(kit::BODY));
            if kit::secondary_button(ui, "Copy steps").clicked() {
                ui.ctx().copy_text(entry.text.clone());
            }
        }
        match entry.code() {
            Some(code) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(code).monospace().size(kit::BODY));
                    if kit::secondary_button(ui, "Copy code").clicked() {
                        ui.ctx().copy_text(code.to_string());
                    }
                });
            }
            None if entry.text.is_empty() => {
                ui.label(egui::RichText::new("A note only: no code to copy.").size(kit::SMALL));
            }
            None => {}
        }
    });
    ui.add_space(6.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::patch_manager::parse_known_discoveries;

    const LIST: &str = r#"{"version":2,"entries":[
      {"system":"Sega - Mega Drive - Genesis","game":"G (USA)","tier":"verified","kind":"button_sequence","title":"Warp","text":"Pause, then A+B.","revision":"USA","sha1":"34deb427aaaa","tested":"emulator"},
      {"system":"Sega - Mega Drive - Genesis","game":"G (USA)","tier":"research_note","kind":"note","title":"Note","text":"Found a test string."},
      {"system":"Sega - Mega Drive - Genesis","game":"G (USA)","tier":"lead","kind":"note","title":"Lead","text":"Unresolved."},
      {"system":"Sega - Mega Drive - Genesis","game":"G (USA)","tier":"known_untested","kind":"code","title":"Published","native":{"format":"retroarch_cht","code":"1234"}}
    ]}"#;

    #[test]
    fn every_tier_draws_readably_at_every_scale_without_applying_anything() {
        let list = parse_known_discoveries(LIST.as_bytes()).unwrap();
        for scale in [1.0_f32, 1.5, 2.0] {
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(scale);
            for _ in 0..2 {
                let _ = ctx.run(egui::RawInput::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        for entry in list.search("", 10) {
                            row(ui, entry, None);
                        }
                    });
                });
            }
        }
        // Every entry is a plain, never-enabled record.
        assert_eq!(list.search("", 10).len(), 4);
    }
}
