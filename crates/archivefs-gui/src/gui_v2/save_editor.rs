//! Blue page: edit saved games.
//!
//! Opens a save, shows its named values, and lets the person change them on a
//! copy in memory. Nothing is written until the original and proposed values
//! have been shown and confirmed. All file work happens on a worker thread
//! through `archivefs_core::save_editor`; this module owns only the page.

use crate::ui::components::{
    ActionStyle, StatusTone, action_button, banner, card, status_badge, tab_row,
};
use crate::ui::theme;
use archivefs_core::save_continuity::discover::DiscoveryRoots;
use archivefs_core::save_editor::{
    self, Change, EditError, Field, FieldKind, SaveDocument, Value,
    commit::{self, Applied, Dirs, Found, Opened, Prepared},
    compare_fields, diff,
};
use archivefs_core::save_snapshots::{SaveRestoreReceipt, history::default_closure_observer};
use eframe::egui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

const SAVE_STATE_WARNING: &str = "Older save states may overwrite your edited save. After editing, \
start the game normally and load your progress using the game's own Continue or Load menu. \
Automatic save-state loading can also cause this.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Values,
    Hex,
    Compare,
}

/// What a finished action did, so a message never claims more than is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice {
    Done,
    /// The file may have been written; it has to be looked at.
    Check,
    NotDone,
}

/// A failed write: `true` when the live save may have changed.
type Failure = (bool, String);

fn failure(error: save_editor::commit::CommitError) -> Failure {
    (error.may_have_changed_the_save(), error.to_string())
}

enum Outcome {
    Found(Box<Found>),
    Opened(
        PathBuf,
        Result<Box<Opened>, String>,
        Option<Box<SaveRestoreReceipt>>,
    ),
    Compared(PathBuf, Result<Box<Compared>, String>),
    Prepared(Result<Box<Prepared>, String>),
    Applied(Result<Box<Applied>, Failure>),
    Undone(Result<bool, Failure>),
    Exported(Result<PathBuf, String>),
}

struct Compared {
    bytes: Vec<u8>,
    /// Only when the other file is a save of the same game.
    document: Option<SaveDocument>,
}

#[derive(Default)]
pub(super) struct State {
    /// `None` until first use: then the current profile. Tests set both.
    roots: Option<DiscoveryRoots>,
    dirs: Option<Dirs>,
    started: bool,
    job: Option<Receiver<Outcome>>,
    busy: Option<&'static str>,
    /// The running job may write the live save.
    writing: bool,
    found: Found,
    opened: Option<Box<Opened>>,
    undo: Option<Box<SaveRestoreReceipt>>,
    prepared: Option<Box<Prepared>>,
    compared: Option<(PathBuf, Box<Compared>)>,
    tab: Tab,
    /// Text being typed, by field id.
    typing: BTreeMap<String, String>,
    /// Shows only values whose name has these words.
    find: String,
    hex_offset: String,
    hex_value: String,
    message: Option<(Notice, String)>,
}

impl State {
    #[cfg(test)]
    pub(super) fn for_home(home: &Path, dirs: Dirs) -> Self {
        Self {
            roots: Some(DiscoveryRoots::under_home(home)),
            dirs: Some(dirs),
            ..Self::default()
        }
    }

    fn dirs(&mut self) -> Result<Dirs, String> {
        if self.dirs.is_none() {
            self.dirs = Some(Dirs::live().map_err(|error| error.to_string())?);
        }
        Ok(self.dirs.clone().expect("set above"))
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        busy: &'static str,
        work: impl FnOnce() -> Outcome + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.job = Some(receiver);
        self.busy = Some(busy);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        });
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        let roots = self.roots.clone().or_else(DiscoveryRoots::current);
        self.start(ctx, "Looking for saves…", move || {
            Outcome::Found(Box::new(match roots {
                Some(roots) => commit::find(&roots),
                None => Found {
                    incomplete: vec!["Your home folder could not be determined.".into()],
                    ..Found::default()
                },
            }))
        });
    }

    /// Opens `path` in the editor. Unsaved edits to another save are dropped
    /// (nothing on disk changes), so callers ask first when there are any.
    pub(super) fn open_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        let dirs = self.dirs().ok();
        self.start(ctx, "Reading the save…", move || {
            let result = commit::read(&path)
                .map(Box::new)
                .map_err(|error| error.to_string());
            let undo = dirs
                .and_then(|dirs| commit::undoable(&path, &dirs))
                .map(Box::new);
            Outcome::Opened(path, result, undo)
        });
    }

    fn compare_with(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.start(ctx, "Reading the other save…", move || {
            let result = commit::read_bytes(&path)
                .map(|bytes| {
                    Box::new(Compared {
                        document: SaveDocument::open(bytes.clone()).ok(),
                        bytes,
                    })
                })
                .map_err(|error| error.to_string());
            Outcome::Compared(path, result)
        });
    }

    fn preview(&mut self, ctx: &egui::Context) {
        let Some(opened) = self.opened.clone() else {
            return;
        };
        let found = self.found.clone();
        match self.dirs() {
            Err(error) => self.message = Some((Notice::NotDone, error)),
            Ok(dirs) => self.start(ctx, "Checking the save is safe to replace…", move || {
                Outcome::Prepared(
                    commit::prepare(&opened, &found, &dirs, &default_closure_observer())
                        .map(Box::new)
                        .map_err(|error| error.to_string()),
                )
            }),
        }
    }

    fn apply(&mut self, ctx: &egui::Context) {
        let Ok(dirs) = self.dirs() else { return };
        let Some(prepared) = self.prepared.take() else {
            return;
        };
        if !self
            .opened
            .as_ref()
            .is_some_and(|open| prepared.matches(open))
        {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        self.writing = self.job.is_none();
        self.start(ctx, "Backing up and replacing the save…", move || {
            Outcome::Applied(
                commit::apply(&prepared, &dirs, now, &default_closure_observer())
                    .map(Box::new)
                    .map_err(failure),
            )
        });
    }

    fn undo(&mut self, ctx: &egui::Context) {
        let Some(receipt) = self.undo.clone() else {
            return;
        };
        self.writing = self.job.is_none();
        self.start(ctx, "Putting the previous save back…", move || {
            Outcome::Undone(commit::undo(&receipt, &default_closure_observer()).map_err(failure))
        });
    }

    fn export(&mut self, ctx: &egui::Context, destination: PathBuf) {
        let Some(opened) = self.opened.clone() else {
            return;
        };
        self.start(ctx, "Writing the copy…", move || {
            Outcome::Exported(
                commit::export(&opened, &destination)
                    .map(|()| destination)
                    .map_err(|error| error.to_string()),
            )
        });
    }

    /// An edit happened: any earlier preview no longer describes it.
    fn edited(&mut self, result: Result<(), EditError>) {
        self.prepared = None;
        self.message = match result {
            Ok(()) => None,
            Err(error) => Some((Notice::NotDone, format!("Not changed: {error}."))),
        };
    }

    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        let outcome = match job.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.busy = None;
                if std::mem::take(&mut self.writing) {
                    let stopped = "the save worker stopped".to_string();
                    self.message = Some(failed_write("", (true, stopped)));
                    self.reopen(ctx);
                } else {
                    let text = "The save worker stopped. Try again.".to_string();
                    self.message = Some((Notice::NotDone, text));
                }
                return;
            }
        };
        self.job = None;
        self.busy = None;
        self.writing = false;
        match outcome {
            Outcome::Found(found) => self.found = *found,
            Outcome::Opened(path, result, undo) => {
                self.prepared = None;
                self.compared = None;
                self.typing.clear();
                self.find.clear();
                self.undo = undo;
                match result {
                    Ok(opened) => self.opened = Some(opened),
                    Err(error) => {
                        self.opened = None;
                        let text = format!("{}: {error}", path.display());
                        self.message = Some(match self.message.take() {
                            Some((notice, earlier)) => (notice, format!("{earlier} {text}")),
                            None => (Notice::NotDone, text),
                        });
                    }
                }
            }
            Outcome::Compared(path, result) => match result {
                Ok(compared) => self.compared = Some((path, compared)),
                Err(error) => self.message = Some((Notice::NotDone, error)),
            },
            Outcome::Prepared(result) => match result {
                // An edit made meanwhile makes the preview worthless.
                Ok(prepared) => {
                    self.prepared = Some(prepared).filter(|ready| {
                        self.opened.as_ref().is_some_and(|open| ready.matches(open))
                    });
                }
                Err(error) => {
                    self.message = Some((Notice::NotDone, format!("Nothing was written: {error}.")))
                }
            },
            Outcome::Applied(result) => {
                let failed = result.as_ref().is_err_and(|(changed, _)| !changed);
                self.message = Some(match result {
                    Ok(applied) if applied.opened_meanwhile => (
                        Notice::Check,
                        "The save was replaced, but a program may have opened it at the same \
                         moment. Close it and check the save. Undo is offered below while the file \
                         still holds exactly what EmuWiz wrote; the previous save is backed up."
                            .into(),
                    ),
                    Ok(_) => (
                        Notice::Done,
                        "The save was replaced. The previous save is backed up and Undo is \
                         available."
                            .into(),
                    ),
                    Err(error) => failed_write("The save was not replaced", error),
                });
                if !failed {
                    self.reopen(ctx);
                }
            }
            Outcome::Undone(result) => {
                let failed = result.as_ref().is_err_and(|(changed, _)| !changed);
                self.message = Some(match result {
                    Ok(true) => (
                        Notice::Check,
                        "The previous save is back, but a program may have opened it at the same \
                         moment. Close it and check the save."
                            .into(),
                    ),
                    Ok(false) => (
                        Notice::Done,
                        "The previous save is back, exactly as it was.".into(),
                    ),
                    Err(error) => failed_write("Undo changed nothing", error),
                });
                if !failed {
                    self.reopen(ctx);
                }
            }
            Outcome::Exported(result) => {
                self.message = Some(match result {
                    Ok(path) => (
                        Notice::Done,
                        format!(
                            "Edited copy written and checked: {}. The original was not changed.",
                            path.display()
                        ),
                    ),
                    Err(error) => (Notice::NotDone, format!("No copy was made: {error}.")),
                });
            }
        }
    }

    fn reopen(&mut self, ctx: &egui::Context) {
        if let Some(path) = self.opened.as_ref().map(|opened| opened.path.clone()) {
            self.open_path(ctx, path);
        }
    }

    fn unsaved(&self) -> bool {
        self.opened
            .as_ref()
            .is_some_and(|opened| opened.document.is_changed())
    }
}

fn failed_write(nothing: &str, (changed, error): Failure) -> (Notice, String) {
    if changed {
        (
            Notice::Check,
            format!(
                "EmuWiz could not confirm the result: {error}. Check the save before starting the \
                 emulator; the previous save is kept in EmuWiz's restore-backups folder."
            ),
        )
    } else {
        (Notice::NotDone, format!("{nothing}: {error}."))
    }
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut State) {
    let ctx = ui.ctx().clone();
    state.poll(&ctx);
    if !state.started {
        state.started = true;
        state.refresh(&ctx);
    }
    let idle = state.job.is_none();
    let can_open = idle && !state.unsaved();
    let mut open = None;
    ui.horizontal_wrapped(|ui| {
        if action_button(ui, "Open a save file…", ActionStyle::Primary, can_open).clicked() {
            open = rfd::FileDialog::new()
                .set_title("Choose a saved game")
                .pick_file();
        }
        if action_button(ui, "Look again", ActionStyle::Secondary, idle).clicked() {
            state.refresh(&ctx);
        }
        if state.unsaved() {
            ui.label("Save or discard your changes before opening another save.");
        }
        if let Some(busy) = state.busy {
            ui.spinner();
            ui.label(busy);
        }
    });
    // With a save open the result is shown beside the buttons that caused it.
    if state.opened.is_none() {
        message(ui, state);
    }
    card(ui, |ui| {
        ui.strong(format!(
            "RetroArch saves EmuWiz can edit ({})",
            state.found.saves.len()
        ));
        if state.found.saves.is_empty() && idle {
            ui.label("None were found. Use “Open a save file…” for a save kept elsewhere.");
        }
        for save in &state.found.saves {
            let name = save
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let selected = state
                .opened
                .as_ref()
                .is_some_and(|opened| opened.path == save.path);
            if ui
                .selectable_label(
                    selected,
                    format!("{}  ·  {}  ·  {name}", save.game, save.platform),
                )
                .on_hover_text(save.path.display().to_string())
                .clicked()
                && can_open
            {
                open = Some(save.path.clone());
            }
        }
        for line in &state.found.incomplete {
            ui.colored_label(theme::warning(ui), format!("Not checked: {line}"));
        }
        ui.collapsing("Supported games", |ui| {
            let mut games = save_editor::supported();
            games.sort_by_key(|format| (format.platform, format.game));
            let mut platform = "";
            for format in games {
                if platform != format.platform {
                    platform = format.platform;
                    ui.add_space(theme::SPACE_XS);
                    ui.strong(platform);
                }
                ui.label(format!("{}. {}", format.game, format.notes));
            }
        });
    });
    if let Some(path) = open {
        state.message = None;
        state.open_path(&ctx, path);
    }
    if state.opened.is_some() {
        card(ui, |ui| opened_save(ui, state, idle));
    }
}

fn message(ui: &mut egui::Ui, state: &State) {
    if let Some((notice, text)) = &state.message {
        let (title, tone) = match notice {
            Notice::Done => ("Done", StatusTone::Success),
            Notice::Check => ("Check the save", StatusTone::Warning),
            Notice::NotDone => ("Not done", StatusTone::Blocked),
        };
        banner(ui, title, text, tone);
    }
}

fn opened_save(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(opened) = &state.opened else { return };
    let info = opened.document.info();
    let export_only = opened.document.export_only();
    ui.heading(info.game);
    ui.label(egui::RichText::new(opened.path.display().to_string()).small());
    ui.horizontal_wrapped(|ui| {
        status_badge(ui, info.platform, StatusTone::Info);
        let checksums = opened.document.checksums();
        if checksums.iter().all(save_editor::Checksum::ok) {
            status_badge(ui, "Checksums correct", StatusTone::Success);
        } else {
            status_badge(ui, "Wrong checksum", StatusTone::Warning);
        }
        if export_only {
            status_badge(ui, "Edited copy only", StatusTone::Info);
        }
    });
    if let Some(reason) = opened.document.needs_repair().map(str::to_string) {
        ui.colored_label(theme::warning(ui), reason);
        ui.label(
            "EmuWiz can recompute the documented checksum. That makes the save load again; it \
             cannot tell whether the data itself was damaged.",
        );
        if action_button(ui, "Repair the checksum", ActionStyle::Secondary, idle).clicked()
            && let Some(opened) = &mut state.opened
        {
            let result = opened.document.repair_checksums();
            state.edited(result);
        }
        message(ui, state);
        return;
    }
    let tabs = [
        (Tab::Values, "Values"),
        (Tab::Hex, "Hex"),
        (Tab::Compare, "Compare"),
    ];
    if let Some(tab) = tab_row(ui, &tabs, state.tab) {
        state.tab = tab;
    }
    ui.add_space(theme::SPACE_XS);
    match state.tab {
        Tab::Values => values(ui, state, idle),
        Tab::Hex => hex(ui, state, idle),
        Tab::Compare => compare(ui, state, idle),
    }
    ui.separator();
    message(ui, state);
    review(ui, state, idle, export_only);
}

fn values(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(opened) = &mut state.opened else {
        return;
    };
    let fields = opened.document.fields();
    let mut edit: Option<(String, Value)> = None;
    ui.horizontal(|ui| {
        ui.label("Find a value");
        ui.add(egui::TextEdit::singleline(&mut state.find).desired_width(200.0));
    });
    let mut groups: Vec<(&str, Vec<&Field>)> = Vec::new();
    for field in fields.iter().filter(|field| found(field, &state.find)) {
        match groups.last_mut() {
            Some((name, list)) if *name == field.group => list.push(field),
            _ => groups.push((&field.group, vec![field])),
        }
    }
    if groups.is_empty() {
        ui.label("No value has that name.");
    }
    for (group, fields) in groups {
        ui.add_space(theme::SPACE_XS);
        ui.strong(group);
        egui::Grid::new(("save_editor", group))
            .num_columns(2)
            .striped(true)
            .show(ui, |ui| {
                for field in fields {
                    ui.label(&field.label);
                    let typing = &mut state.typing;
                    ui.add_enabled_ui(idle, |ui| {
                        if let Some(value) = field_editor(ui, field, typing) {
                            edit = Some((field.id.clone(), value));
                        }
                    });
                    ui.end_row();
                }
            });
    }
    if let Some((id, value)) = edit.filter(|_| idle) {
        let result = opened.document.set(&id, &value);
        state.edited(result);
    }
}

/// Every word of `find` is in the value's name or its group's.
fn found(field: &Field, find: &str) -> bool {
    let name = format!("{} {}", field.group, field.label).to_lowercase();
    let find = find.to_lowercase();
    find.split_whitespace().all(|word| name.contains(word))
}

/// The control for one value. Returns the new value once it is entered.
fn field_editor(
    ui: &mut egui::Ui,
    field: &Field,
    typing: &mut BTreeMap<String, String>,
) -> Option<Value> {
    match (&field.kind, &field.value) {
        (FieldKind::Number { min, max }, Value::Number(current)) => {
            let mut number = *current;
            let response = ui
                .add(
                    egui::DragValue::new(&mut number)
                        .range(*min..=*max)
                        .clamp_existing_to_range(false)
                        .update_while_editing(false),
                )
                .on_hover_text(format!("{min} to {max}"));
            (response.changed() && number != *current).then_some(Value::Number(number))
        }
        (FieldKind::Choice(options), Value::Number(current)) => {
            let mut chosen = *current;
            egui::ComboBox::from_id_salt(&field.id)
                .selected_text(field.display())
                .show_ui(ui, |ui| {
                    for (value, name) in *options {
                        ui.selectable_value(&mut chosen, *value, *name);
                    }
                });
            (chosen != *current).then_some(Value::Number(chosen))
        }
        (FieldKind::Toggle, Value::Toggle(current)) => {
            let mut on = *current;
            ui.checkbox(&mut on, "")
                .changed()
                .then_some(Value::Toggle(on))
        }
        (FieldKind::Text { max_chars }, Value::Text(current)) => {
            let text = typing
                .entry(field.id.clone())
                .or_insert_with(|| current.clone());
            let response = ui.add(
                egui::TextEdit::singleline(text)
                    .char_limit(*max_chars)
                    .desired_width(140.0),
            );
            if !response.lost_focus() {
                return None;
            }
            let entered = typing.remove(&field.id)?;
            (entered != *current).then_some(Value::Text(entered))
        }
        _ => {
            ui.label(field.display());
            None
        }
    }
}

fn hex(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(opened) = &mut state.opened else {
        return;
    };
    ui.label(
        "Rows that differ from the original are highlighted. A byte change is kept only if the \
         whole save still passes the game's checks; checksums are recomputed for you.",
    );
    let mut set = None;
    ui.horizontal(|ui| {
        ui.label("Offset");
        ui.add(egui::TextEdit::singleline(&mut state.hex_offset).desired_width(80.0));
        ui.label("Byte");
        ui.add(egui::TextEdit::singleline(&mut state.hex_value).desired_width(40.0));
        let parsed = diff::parse_hex(&state.hex_offset)
            .zip(diff::parse_hex(&state.hex_value).and_then(|value| u8::try_from(value).ok()));
        if action_button(
            ui,
            "Set byte",
            ActionStyle::Secondary,
            idle && parsed.is_some(),
        )
        .clicked()
        {
            set = parsed;
        }
    });
    let changed = diff::rows(&diff::ranges(
        opened.document.original(),
        opened.document.working(),
    ));
    hex_rows(ui, opened.document.working(), "save_editor_hex", &changed);
    if let Some((offset, value)) = set {
        let result = opened.document.set_byte(offset, value);
        state.typing.clear();
        state.edited(result);
    }
}

fn hex_rows(ui: &mut egui::Ui, bytes: &[u8], list_name: &str, marked: &[usize]) {
    let height = ui.text_style_height(&egui::TextStyle::Monospace);
    egui::ScrollArea::vertical()
        .id_salt(list_name)
        .max_height(320.0)
        .auto_shrink([false, true])
        .show_rows(ui, height, bytes.len().div_ceil(diff::ROW), |ui, rows| {
            for row in rows {
                let text = egui::RichText::new(diff::hex_row(bytes, row)).monospace();
                ui.label(if marked.binary_search(&row).is_ok() {
                    text.color(theme::warning(ui))
                } else {
                    text
                });
            }
        });
}

fn compare(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let mut choose = None;
    if action_button(
        ui,
        "Compare with another save…",
        ActionStyle::Secondary,
        idle,
    )
    .clicked()
    {
        choose = rfd::FileDialog::new()
            .set_title("Choose a save to compare with")
            .pick_file();
    }
    if let (Some(opened), Some((path, other))) = (&state.opened, &state.compared) {
        ui.label(format!("This save, compared with {}", path.display()));
        let ranges = diff::ranges(opened.document.working(), &other.bytes);
        let bytes: usize = ranges.iter().map(ExactSizeIterator::len).sum();
        ui.label(format!(
            "{bytes} byte(s) differ, in {} place(s).",
            ranges.len()
        ));
        match other
            .document
            .as_ref()
            .and_then(|other| compare_fields(&opened.document, other))
        {
            Some(changes) if changes.is_empty() => {
                ui.label("No named value differs.");
            }
            Some(changes) => change_table(ui, &changes, "This save", "The other save"),
            None => {
                ui.label(
                    "The other file is not a save of the same game that EmuWiz can edit, so only \
                     bytes are compared.",
                );
            }
        }
        let rows = diff::rows(&ranges);
        ui.columns(2, |columns| {
            columns[0].strong("This save");
            hex_rows(
                &mut columns[0],
                opened.document.working(),
                "save_editor_left",
                &rows,
            );
            columns[1].strong("The other save");
            hex_rows(&mut columns[1], &other.bytes, "save_editor_right", &rows);
        });
    }
    if let Some(path) = choose {
        state.compare_with(&ui.ctx().clone(), path);
    }
}

fn change_table(ui: &mut egui::Ui, changes: &[Change], before: &str, after: &str) {
    egui::Grid::new(("save_editor_changes", before))
        .num_columns(4)
        .striped(true)
        .show(ui, |ui| {
            for heading in ["", "Value", before, after] {
                ui.label(egui::RichText::new(heading).small().strong());
            }
            ui.end_row();
            for change in changes {
                ui.label(&change.group);
                ui.label(&change.label);
                ui.label(&change.before);
                ui.label(egui::RichText::new(&change.after).strong());
                ui.end_row();
            }
        });
}

/// Original and proposed values, then the ways to keep them.
fn review(ui: &mut egui::Ui, state: &mut State, idle: bool, export_only: bool) {
    let ctx = ui.ctx().clone();
    let Some(opened) = &state.opened else { return };
    let changes = opened.document.changes();
    if changes.is_empty() {
        ui.label("No changes yet.");
        if state.undo.is_some()
            && action_button(ui, "Undo last replacement", ActionStyle::Undo, idle)
                .on_hover_text("Puts back the save from before EmuWiz last replaced this file.")
                .clicked()
        {
            state.undo(&ctx);
        }
        return;
    }
    ui.strong("Proposed changes");
    change_table(ui, &changes, "Original", "Proposed");
    banner(ui, "Save states", SAVE_STATE_WARNING, StatusTone::Warning);
    let path = opened.path.clone();
    let refusals = state.prepared.as_ref().map(|prepared| prepared.refusals());
    match refusals {
        Some(refusals) if refusals.is_empty() => {
            banner(
                ui,
                "Replace this save?",
                &format!(
                    "{} will be replaced with the proposed values above. The save as it is now is \
                     backed up first, and Undo puts it back.",
                    path.display()
                ),
                StatusTone::Warning,
            );
            let (mut confirm, mut cancel) = (false, false);
            ui.horizontal(|ui| {
                confirm =
                    action_button(ui, "Replace the save", ActionStyle::Primary, idle).clicked();
                cancel = action_button(ui, "Cancel", ActionStyle::Quiet, idle).clicked();
            });
            if confirm {
                state.apply(&ctx);
            } else if cancel {
                state.prepared = None;
            }
            return;
        }
        Some(refusals) => {
            banner(
                ui,
                "This save cannot be replaced now",
                &refusals.join("; "),
                StatusTone::Blocked,
            );
        }
        None => {}
    }
    ui.horizontal_wrapped(|ui| {
        if !export_only
            && action_button(ui, "Replace the save…", ActionStyle::Primary, idle).clicked()
        {
            state.message = None;
            state.preview(&ctx);
        }
        if action_button(ui, "Save an edited copy…", ActionStyle::Secondary, idle).clicked()
            && let Some(destination) = rfd::FileDialog::new()
                .set_title("Choose a new file for the edited copy")
                .set_file_name(copy_name(&path))
                .save_file()
        {
            state.export(&ctx, destination);
        }
        if action_button(ui, "Discard changes", ActionStyle::Quiet, idle).clicked()
            && let Some(opened) = &mut state.opened
        {
            opened.document.discard_changes();
            state.typing.clear();
            state.prepared = None;
            state.message = None;
        }
    });
}

fn copy_name(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    match path.extension() {
        Some(extension) => format!("{stem} (edited).{}", extension.to_string_lossy()),
        None => format!("{stem} (edited)"),
    }
}

#[cfg(test)]
#[path = "save_editor_tests.rs"]
mod tests;
