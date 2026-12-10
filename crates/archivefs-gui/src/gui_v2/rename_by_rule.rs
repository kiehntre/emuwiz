//! "Rename by rule" on the Rename Games page: find-and-replace, a template or
//! a tidy-up of the current names for the games in scope. It needs no
//! verified catalogue identity and no master ROM root. Each row is the
//! one-game rename's own preview (journal, saves, library rebinding, Undo in
//! History), computed on a worker; nothing is read or changed on the GUI
//! thread, and nothing changes until the person confirms.
use std::sync::mpsc::{Receiver, TryRecvError};

use archivefs_core::dat::rom_organisation::game_rename::RetroArchSaveLocations;
use archivefs_core::dat::rom_organisation::name_sources::{
    NameSource, RuleGame, RuleRow, apply_by_rule, preview_by_rule, rule_previews,
};
use eframe::egui;

use super::App;
use crate::rom_organisation_page::scope::OrganisationScope;
use crate::ui::page_kit::{self, Chip};

/// A name picked for one game: its path and where the name comes from.
type ChosenName = (std::path::PathBuf, NameSource);

/// One game's outcome of an apply: its path and the History id or the reason.
type AppliedRow = (std::path::PathBuf, Result<String, String>);

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) enum RuleKind {
    #[default]
    FindReplace,
    Template,
    Cleanup,
    Catalogue,
}

#[derive(Default)]
pub(super) struct RuleState {
    pub kind: RuleKind,
    pub find: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub template: String,
    pub rows: Vec<RuleRow>,
    /// A name chosen for one game (typed, or one of its candidates): it
    /// replaces the rule's result for that game.
    pub overrides: std::collections::HashMap<std::path::PathBuf, NameSource>,
    /// Typed name being edited per game.
    pub typing: std::collections::HashMap<std::path::PathBuf, String>,
    /// "Keep the library title as it is" (default: the title follows the
    /// file name when it was made from it). A title the person set is never
    /// overwritten either way.
    pub keep_title: bool,
    /// Also rename each game's own folder when it holds only that game.
    pub with_folder: bool,
    previewing: Option<Receiver<Vec<RuleRow>>>,
    applying: Option<Receiver<Vec<AppliedRow>>>,
    pub message: Option<String>,
    /// Test seam: library database, History folder and save locations.
    pub paths: Option<(
        std::path::PathBuf,
        std::path::PathBuf,
        RetroArchSaveLocations,
    )>,
}

impl RuleState {
    pub fn source(&self) -> NameSource {
        match self.kind {
            RuleKind::FindReplace => NameSource::FindReplace {
                find: self.find.clone(),
                replace: self.replace.clone(),
                case_sensitive: self.case_sensitive,
            },
            RuleKind::Template => NameSource::Template(self.template.clone()),
            RuleKind::Cleanup => NameSource::Cleanup,
            RuleKind::Catalogue => NameSource::Catalogue,
        }
    }

    pub fn busy(&self) -> bool {
        self.previewing.is_some() || self.applying.is_some()
    }

    fn locations(
        &self,
    ) -> Result<
        (
            std::path::PathBuf,
            std::path::PathBuf,
            RetroArchSaveLocations,
        ),
        String,
    > {
        match &self.paths {
            Some(paths) => Ok(paths.clone()),
            None => Ok((
                archivefs_core::default_database_path()
                    .map_err(|e| format!("Could not find the library: {e}"))?,
                archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
                    .map_err(|e| format!("History is unavailable, so nothing was changed: {e}"))?,
                RetroArchSaveLocations::discover(),
            )),
        }
    }

    /// Starts the read-only preview on a worker.
    pub fn start_preview(&mut self, games: Vec<RuleGame>) {
        self.message = None;
        self.rows.clear();
        let (database, _, saves) = match self.locations() {
            Ok(paths) => paths,
            Err(reason) => {
                self.message = Some(reason);
                return;
            }
        };
        let source = self.source();
        let overrides = self.overrides.clone();
        let with_folder = self.with_folder;
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rows = match archivefs_core::Database::open_read_only(&database) {
                Ok(db) => {
                    // Read from the person's settings, on the worker.
                    let catalogues = if cfg!(test) {
                        Default::default()
                    } else {
                        archivefs_core::dat::reaudit::ReauditCatalogues::load_default()
                            .map(|loaded| loaded.configured())
                            .unwrap_or_default()
                    };
                    preview_by_rule(
                        &db,
                        &games,
                        &source,
                        &overrides,
                        &catalogues,
                        1,
                        &saves,
                        with_folder,
                    )
                }
                Err(error) => games
                    .iter()
                    .map(|game| RuleRow {
                        source: game.path.clone(),
                        title: game.title.clone(),
                        current: String::new(),
                        proposed: None,
                        candidates: Vec::new(),
                        preview: Err(format!("Could not open the library: {error}")),
                    })
                    .collect(),
            };
            let _ = sender.send(rows);
        });
        self.previewing = Some(receiver);
    }

    /// Starts the apply of the reviewed rows on a worker.
    pub fn start_apply(&mut self) {
        let (database, journal, saves) = match self.locations() {
            Ok(paths) => paths,
            Err(reason) => {
                self.message = Some(reason);
                return;
            }
        };
        let rows = std::mem::take(&mut self.rows);
        let keep_title = self.keep_title;
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use archivefs_core::dat::rom_organisation::game_rename::{
                ApprovalSurface, approve_preview,
            };
            let done = match archivefs_core::Database::open_existing(&database) {
                Ok(db) => {
                    // The person pressed Apply on the preview shown: the
                    // approval is for exactly those previews, one transaction.
                    let previews = rule_previews(&rows, keep_title);
                    let refs: Vec<_> = previews.iter().collect();
                    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
                    let result = apply_by_rule(
                        &previews,
                        &approval,
                        &db,
                        &journal,
                        &std::sync::atomic::AtomicBool::new(false),
                        &saves,
                    );
                    previews
                        .iter()
                        .map(|preview| (preview.source.clone(), result.clone()))
                        .collect()
                }
                Err(error) => vec![(
                    std::path::PathBuf::new(),
                    Err(format!("Could not open the library: {error}")),
                )],
            };
            let _ = sender.send(done);
        });
        self.applying = Some(receiver);
    }

    /// Collects a finished worker. Returns the renamed paths when an apply
    /// finished (the caller reloads the library).
    pub fn poll(&mut self) -> Option<Vec<std::path::PathBuf>> {
        if let Some(receiver) = &self.previewing {
            match receiver.try_recv() {
                Ok(rows) => {
                    self.rows = rows;
                    self.previewing = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.previewing = None,
            }
        }
        let done = match &self.applying {
            Some(receiver) => match receiver.try_recv() {
                Ok(done) => Some(done),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Vec::new()),
            },
            None => None,
        };
        let done = done?;
        self.applying = None;
        let renamed: Vec<_> = done
            .iter()
            .filter(|(_, result)| result.is_ok())
            .map(|(path, _)| path.clone())
            .collect();
        let failed: Vec<String> = done
            .iter()
            .filter_map(|(path, result)| {
                result
                    .as_ref()
                    .err()
                    .map(|why| format!("{}: {why}", path.display()))
            })
            .collect();
        self.message = Some(if failed.is_empty() {
            format!(
                "Renamed {} file{}. One Undo in History puts them all back.",
                renamed.len(),
                if renamed.len() == 1 { "" } else { "s" }
            )
        } else {
            format!(
                "Renamed {} file{}; {} could not be renamed and was left as it was. {}",
                renamed.len(),
                if renamed.len() == 1 { "" } else { "s" },
                failed.len(),
                failed.join(" ")
            )
        });
        Some(renamed)
    }

    pub fn ready_count(&self) -> usize {
        self.rows.iter().filter(|row| row.preview.is_ok()).count()
    }
}

impl App {
    /// The games the Rename Games page is scoped to, as rule input.
    fn rule_games(&self) -> Vec<RuleGame> {
        let ids: Vec<i64> = match self.canonical_organisation.scope() {
            Some(OrganisationScope::Games { games, .. })
            | Some(OrganisationScope::Platforms { games, .. }) => {
                games.iter().map(|game| game.archive_id).collect()
            }
            _ => Vec::new(),
        };
        ids.into_iter()
            .filter_map(|id| self.library.game(id))
            .map(|game| RuleGame {
                path: game.archive.absolute_path.clone(),
                title: game.title.clone(),
                platform: game.platform.clone(),
            })
            .collect()
    }

    pub(super) fn rename_rule_card(&mut self, ui: &mut egui::Ui) {
        if let Some(renamed) = self.rename_rule.poll() {
            if !renamed.is_empty() {
                self.game_rename.reload_pending = true;
                self.send(0, super::Command::LoadRepairHistory);
            }
            ui.ctx().request_repaint();
        }
        if self.rename_rule.busy() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        let games = self.rule_games();
        let busy = self.rename_rule.busy() || self.canonical_organisation_job.is_some();
        let mut preview = false;
        let mut apply = false;
        let mut rechoose = false;
        let state = &mut self.rename_rule;
        page_kit::card_frame(ui, |ui| {
            page_kit::section_title(ui, "Rename by rule");
            ui.label(
                egui::RichText::new(
                    "Change the file names of the games in scope with find and replace, a template or a tidy-up. This needs no verified catalogue match. It changes the file name; the game's title follows only when it was made from the old file name, and a title you set yourself is kept.",
                )
                .size(page_kit::BODY),
            );
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut state.kind, RuleKind::FindReplace, "Find and replace");
                ui.selectable_value(&mut state.kind, RuleKind::Template, "Template");
                ui.selectable_value(&mut state.kind, RuleKind::Cleanup, "Tidy up names");
                ui.selectable_value(&mut state.kind, RuleKind::Catalogue, "Catalogue name");
            });
            match state.kind {
                RuleKind::FindReplace => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Find");
                        ui.text_edit_singleline(&mut state.find);
                        ui.label("Replace with");
                        ui.text_edit_singleline(&mut state.replace);
                        ui.checkbox(&mut state.case_sensitive, "Match case");
                    });
                }
                RuleKind::Template => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Template");
                        ui.text_edit_singleline(&mut state.template);
                    });
                    ui.label(
                        egui::RichText::new(
                            "Fields: {name} the current file name, {title} the game title, {platform}, {n} or {n:3} a number in list order.",
                        )
                        .size(page_kit::SMALL),
                    );
                }
                RuleKind::Cleanup => {
                    ui.label(
                        egui::RichText::new(
                            "Turns underscores into spaces and removes extra spaces.",
                        )
                        .size(page_kit::SMALL),
                    );
                }
                RuleKind::Catalogue => {
                    ui.label(
                        egui::RichText::new(
                            "Each game gets the name from its current, verified catalogue check. A game with no check, or with catalogues that disagree, is listed with the reason; pick one of its names below, or type one.",
                        )
                        .size(page_kit::SMALL),
                    );
                }
            }
            ui.radio_value(
                &mut state.keep_title,
                false,
                "Also update the library title (when it was made from the file name)",
            );
            ui.radio_value(
                &mut state.keep_title,
                true,
                "Keep the library title as it is",
            );
            ui.add_enabled_ui(!busy && !games.is_empty(), |ui| {
                if page_kit::secondary_button(ui, "Preview names").clicked() {
                    preview = true;
                }
            });
            if games.is_empty() {
                ui.label(
                    egui::RichText::new("Choose games or a platform first.").size(page_kit::SMALL),
                );
            }
            if let Some(message) = &state.message {
                ui.label(egui::RichText::new(message).size(page_kit::BODY));
            }
            if state.busy() {
                ui.label(
                    egui::RichText::new("Working. You can leave this page.").size(page_kit::BODY),
                );
            }
            if !state.rows.is_empty() {
                let ready = state.ready_count();
                page_kit::status_chip(ui, &format!("Ready to rename: {ready}"), Chip::Good);
                egui::ScrollArea::vertical()
                    .id_salt("rename-rule-rows")
                    .max_height(360.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let mut chosen: Option<ChosenName> = None;
                        for row in &state.rows {
                            ui.push_id(&row.source, |ui| {
                                ui.label(
                                    egui::RichText::new(format!("File name: {}", row.current))
                                        .size(page_kit::BODY)
                                        .strong(),
                                );
                                match &row.preview {
                                    Ok(preview) => {
                                        ui.label(format!(
                                            "becomes {}  (library title shown: {})",
                                            preview.new_file_name, row.title
                                        ));
                                    }
                                    Err(why) => {
                                        ui.label(
                                            egui::RichText::new(format!("Not renamed: {why}"))
                                                .size(page_kit::SMALL),
                                        );
                                    }
                                }
                                for candidate in &row.candidates {
                                    if ui
                                        .small_button(format!(
                                            "Use \"{}\" ({})",
                                            candidate.stem, candidate.label
                                        ))
                                        .clicked()
                                    {
                                        chosen = Some((
                                            row.source.clone(),
                                            NameSource::Candidate(candidate.clone()),
                                        ));
                                    }
                                }
                                ui.horizontal(|ui| {
                                    let typed = state.typing.entry(row.source.clone()).or_default();
                                    ui.add(
                                        egui::TextEdit::singleline(typed)
                                            .hint_text("or type a name for this game")
                                            .desired_width(240.0),
                                    );
                                    if !typed.trim().is_empty()
                                        && ui.small_button("Use typed name").clicked()
                                    {
                                        chosen = Some((
                                            row.source.clone(),
                                            NameSource::Typed(typed.trim().to_owned()),
                                        ));
                                    }
                                });
                                ui.separator();
                            });
                        }
                        if let Some((path, source)) = chosen {
                            state.overrides.insert(path, source);
                            rechoose = true;
                        }
                    });
                ui.add_enabled_ui(!busy && ready > 0, |ui| {
                    if page_kit::primary_button(
                        ui,
                        &format!("Rename {ready} file{}", if ready == 1 { "" } else { "s" }),
                    )
                    .clicked()
                    {
                        apply = true;
                    }
                });
            }
        });
        if preview || rechoose {
            self.rename_rule.start_preview(games);
        }
        if apply {
            self.rename_rule.start_apply();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Find and replace previews and renames games with no catalogue match
    /// and no master ROM root, on the worker, and reports the outcome.
    #[test]
    fn find_and_replace_renames_games_without_a_catalogue_identity() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(root.join("nes")).unwrap();
        let game = root.join("nes").join("zelda_FINAL v2.nes");
        std::fs::write(&game, b"NES\x1a synthetic").unwrap();
        let database = temp.path().join("library.sqlite3");
        let mut db = archivefs_core::Database::open_or_create(&database).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = archivefs_core::Archive::from_path_in_root(&game, &root).unwrap();
        let id = db
            .upsert_archive(folder, &root, &archive)
            .unwrap()
            .archive_id;
        db.set_manual_platform(id, "nes").unwrap();
        drop(db);

        let mut state = RuleState {
            find: "_FINAL v2".into(),
            replace: "".into(),
            paths: Some((database, temp.path().join("journal"), Default::default())),
            ..Default::default()
        };
        state.start_preview(vec![RuleGame {
            path: game.clone(),
            title: "zelda_FINAL v2".into(),
            platform: "NES".into(),
        }]);
        let wait = |state: &mut RuleState| {
            for _ in 0..200 {
                let done = state.poll();
                if !state.busy() {
                    return done;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            panic!("worker did not finish");
        };
        wait(&mut state);
        assert_eq!(
            state.ready_count(),
            1,
            "{:?}",
            state.rows[0].preview.as_ref().err()
        );
        assert!(game.exists(), "a preview changes nothing");
        state.start_apply();
        let renamed = wait(&mut state).expect("apply finished");
        assert_eq!(renamed, vec![game.clone()]);
        assert!(root.join("nes").join("zelda.nes").exists() && !game.exists());
        assert!(
            state
                .message
                .as_deref()
                .unwrap()
                .starts_with("Renamed 1 file.")
        );
    }

    struct Fixture {
        temp: tempfile::TempDir,
        root: std::path::PathBuf,
        database: std::path::PathBuf,
    }

    /// A library with one game per `(folder, file)` (the folder inside `nes`).
    fn fixture(games: &[(&str, &str)]) -> (Fixture, Vec<RuleGame>) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(root.join("nes")).unwrap();
        let database = temp.path().join("library.sqlite3");
        let mut db = archivefs_core::Database::open_or_create(&database).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let mut out = Vec::new();
        for (dir, file) in games {
            let folder_path = if dir.is_empty() {
                root.join("nes")
            } else {
                root.join("nes").join(dir)
            };
            std::fs::create_dir_all(&folder_path).unwrap();
            let path = folder_path.join(file);
            std::fs::write(&path, format!("NES\x1a synthetic {file}")).unwrap();
            let archive = archivefs_core::Archive::from_path_in_root(&path, &root).unwrap();
            let id = db
                .upsert_archive(folder, &root, &archive)
                .unwrap()
                .archive_id;
            db.set_manual_platform(id, "nes").unwrap();
            out.push(RuleGame {
                title: path.file_stem().unwrap().to_string_lossy().into_owned(),
                path,
                platform: "NES".into(),
            });
        }
        (
            Fixture {
                temp,
                root,
                database,
            },
            out,
        )
    }

    fn wait(state: &mut RuleState) -> Option<Vec<std::path::PathBuf>> {
        for _ in 0..400 {
            let done = state.poll();
            if !state.busy() {
                return done;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        panic!("worker did not finish");
    }

    fn state_for(f: &Fixture) -> RuleState {
        RuleState {
            paths: Some((
                f.database.clone(),
                f.temp.path().join("journal"),
                Default::default(),
            )),
            ..Default::default()
        }
    }

    /// "Also rename a game's own folder" renames a game that has a folder of
    /// its own to itself and keeps the folder of one that shares it, saying why.
    #[test]
    fn the_folder_option_renames_own_folders_and_keeps_shared_ones() {
        let (f, games) = fixture(&[("Alpha_FINAL", "Alpha_FINAL.nes"), ("", "Beta_FINAL.nes")]);
        let mut state = state_for(&f);
        state.find = "_FINAL".into();
        state.with_folder = true;
        state.start_preview(games);
        wait(&mut state);
        assert_eq!(state.ready_count(), 2, "{:?}", state.rows);
        let kept = state.rows[1].preview.as_ref().unwrap();
        assert!(
            kept.notes
                .iter()
                .any(|note| note.contains("folder is kept")),
            "{:?}",
            kept.notes
        );
        state.start_apply();
        wait(&mut state);
        assert!(f.root.join("nes").join("Alpha").join("Alpha.nes").exists());
        assert!(!f.root.join("nes").join("Alpha_FINAL").exists());
        assert!(f.root.join("nes").join("Beta.nes").exists());
    }

    /// "Keep the library title as it is" leaves the shown title alone.
    #[test]
    fn the_keep_title_option_leaves_the_library_title_as_it_is() {
        let (f, games) = fixture(&[("", "Gamma_FINAL.nes")]);
        let mut state = state_for(&f);
        state.find = "_FINAL".into();
        state.keep_title = true;
        state.start_preview(games);
        wait(&mut state);
        state.start_apply();
        wait(&mut state);
        let db = archivefs_core::Database::open_read_only(&f.database).unwrap();
        let id = db
            .find_archive_id_by_absolute_path(&f.root.join("nes").join("Gamma.nes"))
            .unwrap()
            .expect("renamed game keeps its library entry");
        let title: String = rusqlite::Connection::open(&f.database)
            .unwrap()
            .query_row("SELECT display_name FROM archives WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(title.starts_with("Gamma_FINAL"), "{title}");
    }

    /// "Catalogue name" as the source for all games: a game with no verified
    /// check is listed with the reason and is not renamed.
    #[test]
    fn the_catalogue_source_lists_a_game_with_no_verified_name_with_its_reason() {
        let (f, games) = fixture(&[("", "Delta.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::Catalogue;
        state.start_preview(games);
        wait(&mut state);
        assert_eq!(state.ready_count(), 0);
        let why = state.rows[0].preview.as_ref().err().unwrap();
        assert!(why.contains("No verified catalogue name"), "{why}");
    }
}
