//! ROSETTA Research Centre: pick games from the Wizzy library, choose how to investigate them,
//! then Start, Pause, Resume or Stop. The research runs in a separate worker process, so it
//! cannot freeze this window; the page only shows what the worker reports. Nothing starts until
//! Start is pressed, and only Mega Drive has the disassembler and emulator tools so far: other
//! systems are shown as not supported instead of pretending.
use std::collections::BTreeSet;

use archivefs_core::rosetta_bridge::JobRequest;
use eframe::egui;

use super::App;
use super::rosetta_hub::{Reply, Rosetta};
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

/// Most games listed at once (the filter narrows the rest).
const MAX_LISTED: usize = 60;
const MODES: [(&str, &str, &str); 3] = [
    (
        "independent",
        "Investigate the game itself",
        "Read the game's code, follow references to hidden menus and test ideas in a disposable emulator session. No internet research.",
    ),
    (
        "documented",
        "Previously documented discoveries",
        "Try codes that others published for exactly this game file in a disposable emulator session.",
    ),
    (
        "combined",
        "Combined",
        "Investigate the code, using what is documented only as a hint to check.",
    ),
];

pub(super) struct Form {
    /// The system being researched (an id from `SYSTEMS`).
    pub system: String,
    pub mode: String,
    pub chosen_profiles: BTreeSet<String>,
    pub chosen_games: BTreeSet<i64>,
    pub filter: String,
    /// Same budget for every model in a comparison; empty = each profile's own.
    pub minutes: String,
    pub turns: String,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            system: "megadrive".into(),
            mode: "independent".into(),
            chosen_profiles: BTreeSet::new(),
            chosen_games: BTreeSet::new(),
            filter: String::new(),
            minutes: String::new(),
            turns: String::new(),
        }
    }
}

/// The systems this window knows how to pick games for: (id as the research tools know it, label, library platform name).
const SYSTEMS: [(&str, &str, &str); 2] = [
    ("megadrive", "Mega Drive", "MegaDrive"),
    ("snes", "Super Nintendo", "SNES"),
];

/// Which research system can take this library game as a plain game file, if any. Archives are never offered: research needs a
/// plain file it can copy. A game is matched by what it is, never by its name alone.
pub(super) fn research_system_of(game: &super::library::Game) -> Option<&'static str> {
    let kind = game.archive.archive_kind.as_str();
    if kind == "megadrive_rom" {
        return Some("megadrive");
    }
    let ext = game
        .archive
        .absolute_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if kind == "direct_game_image"
        && game.platform == SYSTEMS[1].2
        && matches!(ext.as_deref(), Some("sfc" | "smc"))
    {
        return Some("snes");
    }
    None
}

fn system_label(id: &str) -> &'static str {
    SYSTEMS
        .iter()
        .find(|s| s.0 == id)
        .map_or("this system", |s| s.1)
}

impl Rosetta {
    /// Opens the Research Centre with this game already ticked (from Game Details), on that game's system.
    pub(super) fn preselect(&mut self, game: i64, system: Option<&str>) {
        self.research.chosen_games = BTreeSet::from([game]);
        if let Some(system) = system {
            self.research.system = system.to_string();
        }
    }

    /// The research tools report this system as supported (before the list has loaded, only Mega Drive is assumed).
    pub(super) fn system_ready(&self, system: &str) -> bool {
        if self.systems.is_empty() {
            return system == "megadrive";
        }
        self.systems.iter().any(|(id, ok, _)| id == system && *ok)
    }
}

fn wrapped(ui: &mut egui::Ui, text: impl Into<String>, size: f32) {
    ui.add(egui::Label::new(egui::RichText::new(text.into()).size(size)).wrap());
}

impl App {
    pub(super) fn research_centre(&mut self, ui: &mut egui::Ui) {
        kit::page_header(
            ui,
            "Research Centre",
            "Investigate games for hidden menus, debug features and unused content, using an AI model you run yourself.",
            None,
        );
        let ctx = ui.ctx().clone();
        self.rosetta.drain(&ctx);
        if let Err(message) = self.rosetta.bridge.clone() {
            kit::card_frame(ui, |ui| {
                wrapped(
                    ui,
                    format!("The research tools cannot be used. {message}"),
                    kit::BODY,
                );
                wrapped(
                    ui,
                    "Open Settings, AI Providers, and set the ROSETTA folder.",
                    kit::BODY,
                );
                super::ai_providers::helper_update_row(ui, &mut self.rosetta);
            });
            return;
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.research_ask(ui, &ctx);
                self.research_options(ui, &ctx);
                self.research_games(ui);
                self.research_controls(ui, &ctx);
                self.research_activity(ui);
                self.research_compare(ui, &ctx);
            });
    }

    /// The game a question is about: the first ticked here, else the game the person last had open anywhere in EmuWiz.
    fn ask_game_id(&self) -> Option<i64> {
        self.rosetta
            .research
            .chosen_games
            .iter()
            .next()
            .copied()
            .or(self.router.last_game)
    }

    /// Sends the question in the box about the first ticked game to the chosen model. Does nothing when there is no game, model or text.
    pub(super) fn send_question(&mut self, ctx: &egui::Context) {
        let library = self.library.clone();
        let game_id = self.ask_game_id();
        let r = &mut self.rosetta;
        let Some(g) = library.games.iter().find(|g| Some(g.archive.id) == game_id) else {
            return;
        };
        let Some(profile) = r
            .profiles
            .iter()
            .find(|p| p.name == r.ask_profile && !p.model.is_empty())
            .cloned()
        else {
            return;
        };
        let question = r.question.trim().to_string();
        if question.is_empty() || r.asking {
            return;
        }
        let about = archivefs_core::rosetta_bridge::AskGame {
            title: g.title.clone(),
            platform: g.platform.clone(),
            file_name: g
                .archive
                .absolute_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            system: research_system_of(g).unwrap_or_default().to_string(),
            size: g.archive.size_bytes,
            verified: g.dat_exact.is_some(),
            ..Default::default()
        };
        // The file's SHA-1, for an exact Museum match: the one saved with the game's catalogue check, else (nothing saved) the existing
        // Hasheous-check reader works it out from this one file on the worker. It is not saved and is never identity evidence.
        let saved_sha1 = super::known_discoveries_view::game_sha1(g);
        let basis = super::hasheous_check::availability(g);
        let game_path = g.archive.absolute_path.clone();
        // The earlier answered turns of this conversation go along, so a follow-up can refer back to them.
        let history: Vec<(String, String)> = r
            .thread
            .iter()
            .filter_map(|t| match &t.result {
                Ok(a) => Some((t.question.clone(), a.answer.clone())),
                Err(_) => None,
            })
            .collect();
        r.asking = true;
        r.asking_since = Some(std::time::Instant::now());
        r.pending = question.clone();
        r.spawn(ctx, move |b| {
            let mut about = about;
            // The Museum list is a few MB: read it here on the worker, with the Cheats Centre's own loader and matching.
            let (file_sha1, how) = match saved_sha1 {
                Some(sha1) => (Some(sha1), "catalogue check".to_string()),
                // A game on remote or weak storage is never read just to answer a question.
                None if archivefs_core::identity_source::hashing::storage_is_weak(&game_path) => (
                    None,
                    "unavailable: this game is on remote or slow storage, so EmuWiz did not read it for a question"
                        .to_string(),
                ),
                None => match super::hasheous_check::work_out_sha1(
                    &basis,
                    &*super::hasheous_check::configured_roots(),
                    &std::sync::atomic::AtomicBool::new(false),
                    &|_| {},
                ) {
                    Ok(worked) => (Some(worked.sha1), "read just now".to_string()),
                    Err(super::hasheous_check::Refusal::Reason(why)) => {
                        (None, format!("unavailable: {why}"))
                    }
                    Err(super::hasheous_check::Refusal::Cancelled) => {
                        (None, "unavailable: cancelled".to_string())
                    }
                },
            };
            about.hash = how;
            archivefs_core::rosetta_bridge::attach_museum_findings(
                &mut about,
                file_sha1.as_deref(),
            );
            Ok(Reply::Answer(
                b.ask(&profile, None, &question, &about, &history)
                    .map_err(|e| e.to_string()),
            ))
        });
    }

    /// Ask one question about the ticked game. The answer rests on the game's identity, what the collection already holds for that
    /// exact file, and the emulator tools that exist for its system: the line under the answer says which of these were used.
    fn research_ask(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        kit::section_title(ui, "Ask about a game");
        let library = self.library.clone();
        let game_id = self.ask_game_id();
        if self.rosetta.thread_game != game_id && !self.rosetta.asking {
            self.rosetta.thread.clear();
            self.rosetta.thread_game = game_id;
        }
        let game = game_id.and_then(|id| library.games.iter().find(|g| g.archive.id == id));
        let usable: Vec<archivefs_core::rosetta_bridge::Profile> = self
            .rosetta
            .profiles
            .iter()
            .filter(|p| !p.model.is_empty())
            .cloned()
            .collect();
        let r = &mut self.rosetta;
        match game {
            Some(g) => {
                ui.horizontal_wrapped(|ui| {
                    wrapped(
                        ui,
                        format!("About: {} ({})", g.title, g.platform),
                        kit::BODY,
                    );
                    if g.dat_exact.is_some() {
                        kit::status_chip(ui, "Exact catalogue match", Chip::Good);
                    } else {
                        kit::status_chip(ui, "Not verified", Chip::Attention);
                    }
                });
            }
            None => wrapped(
                ui,
                "Open a game (Browse & Play or its page) or tick one in step 3 below, then ask about it.",
                kit::BODY,
            ),
        }
        if usable.is_empty() {
            wrapped(
                ui,
                "Asking needs an AI model with a model chosen. Set one up under Settings, AI Providers.",
                kit::BODY,
            );
        } else {
            if !usable.iter().any(|p| p.name == r.ask_profile) {
                r.ask_profile = usable[0].name.clone();
            }
            ui.horizontal_wrapped(|ui| {
                wrapped(ui, "Model:", kit::BODY);
                for p in &usable {
                    ui.selectable_value(
                        &mut r.ask_profile,
                        p.name.clone(),
                        egui::RichText::new(format!("{} ({})", p.name, p.model)).size(kit::BODY),
                    );
                }
            });
        }
        ui.add(
            egui::TextEdit::multiline(&mut r.question)
                .hint_text("For example: does this game have a debug menu or any hidden features?")
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        let ready = game.is_some()
            && !usable.is_empty()
            && !r.question.trim().is_empty()
            && !r.asking
            && r.bridge.is_ok();
        let asked = ui.add_enabled(ready, egui::Button::new("Ask")).clicked();
        if asked {
            self.send_question(ctx);
        }
        let r = &mut self.rosetta;
        if r.asking {
            ui.horizontal(|ui| {
                ui.spinner();
                let waited = r.asking_since.map_or(0, |t| t.elapsed().as_secs());
                wrapped(
                    ui,
                    format!("Waiting for the model ({waited} s). A local model can take a minute."),
                    kit::SMALL,
                );
                ctx.request_repaint_after(std::time::Duration::from_secs(1));
            });
        }
        if !r.thread.is_empty() && !r.asking && ui.button("New conversation").clicked() {
            r.thread.clear();
        }
        // Newest first, so the answer just asked for is under the box and needs no scrolling.
        for (n, turn) in r.thread.iter().rev().enumerate() {
            let asked = ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("You asked: {}", turn.question)).size(kit::SMALL),
                )
                .wrap(),
            );
            if n == 0 && std::mem::take(&mut r.scroll_to_answer) {
                asked.scroll_to_me(Some(egui::Align::TOP));
            }
            match &turn.result {
                Ok(a) => {
                    kit::card_frame(ui, |ui| show_answer(ui, &a.answer));
                    let g = &a.grounded;
                    wrapped(
                        ui,
                        format!(
                            "Based on: the game's identity ({}); {} finding(s) matched to this exact file by its SHA-1 ({}); {} for the same game name only (not applied); emulator tools for this system: {}. Model {} answered in {:.0}s. Nothing was changed.",
                            if g.verified {
                                "exact catalogue match"
                            } else {
                                "not verified"
                            },
                            g.exact,
                            if g.hash.is_empty() {
                                "no hash"
                            } else {
                                g.hash.as_str()
                            },
                            g.same_game,
                            if g.emulator { "yes" } else { "none yet" },
                            a.model,
                            a.seconds
                        ),
                        kit::SMALL,
                    );
                }
                Err(message) => {
                    kit::card_frame(ui, |ui| {
                        kit::status_chip(ui, "Could not answer", Chip::Attention);
                        wrapped(ui, message.clone(), kit::BODY);
                    });
                }
            }
            ui.add_space(6.0);
        }
        ui.add_space(kit::GAP);
    }

    fn research_options(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let r = &mut self.rosetta;
        kit::section_title(ui, "1 · How to investigate");
        for (id, label, text) in MODES {
            kit::card_frame(ui, |ui| {
                ui.radio_value(
                    &mut r.research.mode,
                    id.to_string(),
                    egui::RichText::new(label).size(kit::H3).strong(),
                );
                wrapped(ui, text, kit::BODY);
            });
            ui.add_space(6.0);
        }
        kit::section_title(ui, "Systems");
        // Supported systems are chips; the rest is one wrapped sentence. A chip per unsupported system wrapped its
        // label inside whatever width was left on the row, so near the edge each word got its own line and the page
        // grew far past its content (seen in the real GUI).
        ui.horizontal_wrapped(|ui| {
            for (id, label, _) in SYSTEMS {
                if !r.system_ready(id) {
                    continue;
                }
                if ui
                    .selectable_label(
                        r.research.system == id,
                        egui::RichText::new(label).size(kit::BODY),
                    )
                    .clicked()
                    && r.research.system != id
                {
                    r.research.system = id.to_string();
                    r.research.chosen_games.clear();
                }
            }
        });
        let others: Vec<&str> = r
            .systems
            .iter()
            .filter(|(id, supported, _)| !*supported || !SYSTEMS.iter().any(|s| s.0 == id))
            .map(|(id, _, _)| id.as_str())
            .collect();
        if !others.is_empty() {
            wrapped(
                ui,
                format!("Not supported yet: {}.", others.join(", ")),
                kit::SMALL,
            );
        }
        wrapped(
            ui,
            "Choose the system above. Only systems with a disassembler and emulator tools can be researched; the others are not wired in yet.",
            kit::SMALL,
        );

        if r.research.mode != "documented" {
            ui.add_space(kit::GAP);
            kit::section_title(ui, "2 · Which model (choose two or more to compare)");
            if r.profiles.is_empty() {
                wrapped(
                    ui,
                    "No AI provider is set up. Add one under Settings, AI Providers.",
                    kit::BODY,
                );
            }
            for p in r.profiles.clone() {
                let ready = p.tools_ok == Some(true) && !p.model.is_empty();
                ui.horizontal_wrapped(|ui| {
                    let mut on = r.research.chosen_profiles.contains(&p.name);
                    if ui
                        .add_enabled(
                            ready,
                            egui::Checkbox::new(
                                &mut on,
                                egui::RichText::new(format!("{}  ({})", p.name, p.model))
                                    .size(kit::BODY),
                            ),
                        )
                        .changed()
                    {
                        if on {
                            r.research.chosen_profiles.insert(p.name.clone());
                        } else {
                            r.research.chosen_profiles.remove(&p.name);
                        }
                    }
                    if !ready {
                        kit::status_chip(
                            ui,
                            "Run Check capabilities in Settings first",
                            Chip::Attention,
                        );
                    }
                });
            }
            if r.research.chosen_profiles.len() > 1 {
                wrapped(
                    ui,
                    "Comparison: every model gets the same games, one after another. Set one budget so they are measured the same way.",
                    kit::SMALL,
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("Minutes per game").size(kit::BODY));
                    ui.add(
                        egui::TextEdit::singleline(&mut r.research.minutes)
                            .desired_width(70.0)
                            .hint_text("12"),
                    );
                    ui.label(egui::RichText::new("Most steps").size(kit::BODY));
                    ui.add(
                        egui::TextEdit::singleline(&mut r.research.turns)
                            .desired_width(70.0)
                            .hint_text("50"),
                    );
                });
            }
        }
        let _ = ctx;
    }

    fn research_games(&mut self, ui: &mut egui::Ui) {
        ui.add_space(kit::GAP);
        kit::section_title(ui, "3 · Which games (from your library)");
        let system = self.rosetta.research.system.clone();
        let label = system_label(&system);
        ui.add(
            egui::TextEdit::singleline(&mut self.rosetta.research.filter)
                .hint_text(format!("Search your {label} games by name..."))
                .font(egui::FontId::proportional(kit::BODY))
                .desired_width(f32::INFINITY),
        );
        let wanted = self.rosetta.research.filter.trim().to_lowercase();
        let library = self.library.clone();
        let platform = SYSTEMS.iter().find(|s| s.0 == system).map_or("", |s| s.2);
        let mega: Vec<_> = library
            .games
            .iter()
            .filter(|g| research_system_of(g) == Some(system.as_str()))
            .collect();
        let others = library
            .games
            .iter()
            .filter(|g| research_system_of(g).is_none() && g.platform == platform)
            .count();
        let shown: Vec<_> = mega
            .iter()
            .filter(|g| wanted.is_empty() || g.title.to_lowercase().contains(&wanted))
            .take(MAX_LISTED)
            .collect();
        wrapped(
            ui,
            format!(
                "{} {label} game file(s) in your library; {} ticked.",
                mega.len(),
                self.rosetta.research.chosen_games.len()
            ),
            kit::SMALL,
        );
        if others > 0 {
            wrapped(
                ui,
                format!(
                    "{others} {label} game(s) inside archives are not listed: research needs a plain game file for now."
                ),
                kit::SMALL,
            );
        }
        if mega.is_empty() {
            wrapped(
                ui,
                format!("No plain {label} game files in your library yet."),
                kit::BODY,
            );
        }
        for g in shown {
            let mut on = self.rosetta.research.chosen_games.contains(&g.archive.id);
            if ui
                .checkbox(
                    &mut on,
                    egui::RichText::new(&g.title)
                        .size(kit::BODY)
                        .color(blue::PRIMARY_TEXT),
                )
                .changed()
            {
                if on {
                    self.rosetta.research.chosen_games.insert(g.archive.id);
                } else {
                    self.rosetta.research.chosen_games.remove(&g.archive.id);
                }
            }
        }
    }

    fn research_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(kit::GAP);
        kit::section_title(ui, "4 · Run");
        let running = self.rosetta.running();
        let paused = self.rosetta.status.state == "paused";
        let labels: &[&str] = if !running {
            &[]
        } else if paused {
            &["Resume", "Stop"]
        } else {
            &["Pause", "Stop"]
        };
        if !running {
            if kit::primary_button(ui, "Start research").clicked() {
                self.start_research(ctx);
            }
        } else if let Some(i) = kit::action_bar(ui, labels[0], &labels[1..]) {
            match (i, paused) {
                (0, true) => self.rosetta.resume(ctx),
                (0, false) => self.rosetta.pause(ctx),
                _ => self.rosetta.stop(ctx),
            }
        }
        wrapped(
            ui,
            "Research uses disposable copies of your game files; your originals, saves and settings are never touched. Anything found is saved turned off, for you to try.",
            kit::SMALL,
        );
    }

    pub(super) fn start_research(&mut self, ctx: &egui::Context) {
        let library = self.library.clone();
        let r = &mut self.rosetta;
        let games: Vec<String> = library
            .games
            .iter()
            .filter(|g| {
                r.research.chosen_games.contains(&g.archive.id)
                    && research_system_of(g) == Some(r.research.system.as_str())
            })
            .map(|g| g.archive.absolute_path.display().to_string())
            .collect();
        let documented = r.research.mode == "documented";
        if games.is_empty() {
            return r.note("Tick at least one game first.");
        }
        if !documented && r.research.chosen_profiles.is_empty() {
            return r.note("Choose at least one AI model first.");
        }
        let parse = |s: &str| s.trim().parse::<u32>().ok().filter(|n| *n > 0);
        let request = JobRequest {
            system: r.research.system.clone(),
            mode: r.research.mode.clone(),
            profiles: if documented {
                Vec::new()
            } else {
                r.research.chosen_profiles.iter().cloned().collect()
            },
            games,
            minutes: parse(&r.research.minutes),
            max_turns: parse(&r.research.turns),
        };
        r.start(ctx, request);
    }

    fn research_activity(&mut self, ui: &mut egui::Ui) {
        let r = &self.rosetta;
        ui.add_space(kit::GAP);
        kit::section_title(ui, "5 · Live activity");
        ui.horizontal_wrapped(|ui| {
            let (text, tone) = match r.status.state.as_str() {
                "running" => ("Running", Chip::Good),
                "paused" => ("Paused", Chip::Attention),
                "finished" => ("Finished", Chip::Neutral),
                _ => ("Not running", Chip::Neutral),
            };
            kit::status_chip(ui, text, tone);
            if let Some(p) = &r.status.progress {
                let g = |k: &str| {
                    p.get(k)
                        .map(|v| v.to_string().trim_matches('"').to_string())
                        .unwrap_or_default()
                };
                wrapped(
                    ui,
                    format!(
                        "Step {} of {}: {} with {}",
                        g("i"),
                        g("total"),
                        g("game"),
                        g("profile")
                    ),
                    kit::BODY,
                );
            }
        });
        for e in &r.status.errors {
            wrapped(
                ui,
                format!(
                    "Problem: {}",
                    e.get("text").and_then(|t| t.as_str()).unwrap_or("")
                ),
                kit::SMALL,
            );
        }
        for res in &r.status.results {
            let n = |k: &str| res.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
            wrapped(
                ui,
                format!(
                    "Done: {}  with {}: {} finding(s), {} with a reproduced screen change, {} s, {} tokens",
                    res.get("file").and_then(|v| v.as_str()).unwrap_or(""),
                    res.get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("documented codes"),
                    n("findings"),
                    n("reproduced"),
                    n("seconds"),
                    n("tokens_in") + n("tokens_out")
                ),
                kit::BODY,
            );
        }
        kit::card_frame(ui, |ui| {
            egui::ScrollArea::vertical().min_scrolled_height(240.0).max_height(320.0).stick_to_bottom(true).auto_shrink([false, true]).show(ui, |ui| {
                if r.activity.is_empty() {
                    wrapped(ui, "Disassembly, references, emulator experiments and the model's reasoning appear here while research runs.", kit::SMALL);
                }
                for line in &r.activity {
                    ui.add(egui::Label::new(egui::RichText::new(line).monospace().size(kit::SMALL)).wrap());
                }
            });
        });
    }

    fn research_compare(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if !self.rosetta.compare_loaded && self.rosetta.busy == 0 {
            self.rosetta.compare_loaded = true;
            self.rosetta.spawn(ctx, |b| b.compare().map(Reply::Compare));
        }
        ui.add_space(kit::GAP);
        kit::section_title(ui, "6 · Comparing models");
        wrapped(
            ui,
            "Every finished run. A finding counts as verified here only when the emulator reproduced a change; you still look at the picture before trusting it.",
            kit::SMALL,
        );
        let mut per: std::collections::BTreeMap<String, [u64; 5]> = Default::default();
        for run in &self.rosetta.compare {
            let n = |k: &str| run.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
            let m = per
                .entry(
                    run.get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string(),
                )
                .or_default();
            m[0] += 1;
            m[1] += n("reproduced");
            m[2] += n("findings");
            m[3] += n("seconds");
            m[4] += n("tokens_in") + n("tokens_out");
        }
        if per.is_empty() {
            wrapped(ui, "No runs yet.", kit::BODY);
        }
        for (model, [runs, verified, findings, secs, tokens]) in per {
            kit::card_frame(ui, |ui| {
                ui.label(egui::RichText::new(model).size(kit::H3).strong());
                wrapped(
                    ui,
                    format!(
                        "{runs} run(s)   {verified} reproduced   {findings} finding(s)   {} min   {tokens} tokens",
                        secs / 60
                    ),
                    kit::BODY,
                );
            });
            ui.add_space(6.0);
        }
    }
}

impl App {
    /// ROSETTA Museum: CALIBURN's Known discoveries list (documented, verified and unresolved), whole.
    /// No second database: this only shows the list the Cheats Centre already loads.
    pub(super) fn rosetta_museum(&mut self, ui: &mut egui::Ui) {
        kit::page_header(
            ui,
            "ROSETTA Museum",
            "Hidden menus, debug features and unused content: documented, independently verified and still unresolved.",
            None,
        );
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.cheats_centre.known.show(ui, None);
            });
    }
}

impl App {
    /// Game Details: one button that opens the Research Centre with this game ticked. A game whose
    /// system the research tools do not support yet is told so, instead of being offered a dead end.
    pub(super) fn detail_investigate_link(
        &mut self,
        ui: &mut egui::Ui,
        game: &super::library::Game,
    ) {
        let system = research_system_of(game);
        let supported = system.is_some_and(|s| self.rosetta.system_ready(s));
        if kit::secondary_button(ui, "Investigate with ROSETTA").clicked() {
            self.rosetta.preselect(game.archive.id, system);
            self.go(super::routes::Route::Tool(
                super::routes::ToolPage::ResearchCentre,
            ));
        }
        if !supported {
            wrapped(
                ui,
                "ROSETTA research supports plain Mega Drive and Super Nintendo game files for now; this game is not supported yet.",
                kit::SMALL,
            );
        }
    }
}

/// Shows a model's answer as plain text: small models write Markdown, and the stars and hashes must not show. A line that is
/// only bold (or a `#` heading) is shown as a heading; other `**` marks are dropped.
fn show_answer(ui: &mut egui::Ui, text: &str) {
    for line in text.lines() {
        let t = line.trim();
        let heading = t.trim_start_matches('#').trim();
        let is_heading = t.starts_with('#')
            || (t.starts_with("**")
                && (t.ends_with("**") || t.ends_with(":**"))
                && t.matches("**").count() == 2);
        let clean = heading.replace("**", "").replace('`', "");
        let clean = if t.starts_with("* ") || t.starts_with("- ") {
            format!(
                "\u{2022} {}",
                clean[2.min(clean.len())..].trim_start_matches([' ', '*'])
            )
        } else {
            clean
        };
        // Single stars are Markdown emphasis (*like this*); a model answer is plain text here.
        let clean = clean.replace('*', "");
        if clean.trim().is_empty() {
            ui.add_space(6.0);
            continue;
        }
        let mut rich = egui::RichText::new(clean).size(kit::BODY);
        if is_heading {
            rich = rich.strong();
        }
        ui.add(egui::Label::new(rich).selectable(true).wrap());
    }
}
