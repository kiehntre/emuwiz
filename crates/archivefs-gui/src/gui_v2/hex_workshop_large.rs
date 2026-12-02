//! The Hex Workshop's view of a large file (over 64 MiB): one section at a
//! time, with search, comparison, checksums, copies and patches streamed
//! through the file on a worker thread so memory stays bounded.
//!
//! All file work goes through `archivefs_core::hex_workshop::sectioned`;
//! the original is only read.

use crate::ui::components::{ActionStyle, StatusTone, action_button, banner, card, status_badge};
use archivefs_core::hex_workshop::checksums::Checksums;
use archivefs_core::hex_workshop::document::HexError;
use archivefs_core::hex_workshop::input::parse_bytes;
use archivefs_core::hex_workshop::patch_export::PatchKind;
use archivefs_core::hex_workshop::sectioned::{
    ByteSource, FileSource, MAX_LISTED_RANGES, MAX_OVERLAY_BYTES, Progress, SectionedDocument,
    StreamDiff,
};
use archivefs_core::safe_read::TrustedRoots;
use archivefs_core::save_editor::diff;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Bytes shown at once (4,096 rows).
pub(super) const VIEW_BYTES: usize = 64 * 1024;
/// Largest file IPS can patch.
const IPS_LIMIT: u64 = 1 << 24;

enum Done {
    Found(u64, Result<Option<u64>, HexError>),
    Compared(PathBuf, Result<(Box<FileSource>, StreamDiff), HexError>),
    /// Whether these are the original's, and the result.
    Summed(bool, Result<Checksums, HexError>),
    /// The revision that was written, and how it went.
    Wrote(u64, Result<String, String>),
}

struct Job {
    done: Receiver<Done>,
    progress: Arc<Progress>,
    what: &'static str,
}

/// The section on screen, read once per position and revision.
struct View {
    start: u64,
    revision: u64,
    edited: Vec<u8>,
    /// Rows that differ from the original.
    changed: Vec<usize>,
    /// The compared file's bytes at the same place, and the differing rows.
    other: Option<(Vec<u8>, Vec<usize>)>,
}

struct Compared {
    path: PathBuf,
    source: Box<FileSource>,
    diff: StreamDiff,
    /// The revision the counts and places are for; an edit since makes
    /// them out of date until the person compares again.
    revision: u64,
}

pub(super) struct Large {
    document: Arc<SectionedDocument>,
    trusted: TrustedRoots,
    job: Option<Job>,
    /// The page is busy elsewhere (opening another file, whose arrival
    /// replaces this document), so nothing may be changed here.
    blocked: bool,
    start: u64,
    view: Option<View>,
    revision: u64,
    kept: Option<u64>,
    changes: Option<(u64, StreamDiff)>,
    offset: String,
    bytes: String,
    find: String,
    /// Where the next search starts: after the last find, or where the
    /// person last moved to.
    search_from: u64,
    /// Bring the section's first row into view on the next frame.
    scroll: bool,
    message: Option<(bool, String)>,
    original_sums: Option<Checksums>,
    working_sums: Option<Checksums>,
    compared: Option<Compared>,
}

impl Large {
    pub(super) fn new(document: Box<SectionedDocument>, trusted: TrustedRoots) -> Self {
        Self {
            document: Arc::from(document),
            trusted,
            job: None,
            blocked: false,
            start: 0,
            view: None,
            revision: 0,
            kept: None,
            changes: None,
            offset: String::new(),
            bytes: String::new(),
            find: String::new(),
            search_from: 0,
            scroll: true,
            message: None,
            original_sums: None,
            working_sums: None,
            compared: None,
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Changes not yet written out as a copy or a patch.
    pub(super) fn unsaved(&self) -> bool {
        self.document.is_modified() && self.kept != Some(self.revision)
    }

    fn start_job(
        &mut self,
        ctx: &egui::Context,
        what: &'static str,
        work: impl FnOnce(&SectionedDocument, &Progress) -> Done + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        let (sender, done) = mpsc::channel();
        let progress = Arc::new(Progress::new());
        let document = Arc::clone(&self.document);
        let shared = Arc::clone(&progress);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let outcome = work(&document, &shared);
            // Let go of the document before saying so, so the page can
            // edit it again at once.
            drop(document);
            let _ = sender.send(outcome);
            ctx.request_repaint();
        });
        self.job = Some(Job {
            done,
            progress,
            what,
        });
    }

    pub(super) fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let outcome = match job.done.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.message = Some((false, "The work stopped unexpectedly.".into()));
                return;
            }
        };
        self.job = None;
        match outcome {
            Done::Found(_, Ok(Some(at))) => {
                self.go_to(at);
                self.search_from = at + 1;
                self.offset = format!("{at:X}");
                self.message = Some((true, format!("Found at {at:X}.")));
            }
            Done::Found(from, Ok(None)) => {
                self.message = Some((
                    false,
                    format!("Not found between {from:X} and the end of the file."),
                ))
            }
            Done::Compared(path, Ok((source, diff))) => {
                self.compared = Some(Compared {
                    path,
                    source,
                    diff,
                    revision: self.revision,
                });
                self.view = None;
            }
            Done::Summed(true, Ok(sums)) => self.original_sums = Some(sums),
            Done::Summed(false, Ok(sums)) => self.working_sums = Some(sums),
            Done::Wrote(revision, result) => {
                self.message = Some(match result {
                    Ok(done) => {
                        self.kept = Some(revision);
                        (true, done)
                    }
                    Err(why) => (false, why),
                })
            }
            Done::Found(_, Err(error))
            | Done::Compared(_, Err(error))
            | Done::Summed(_, Err(error)) => self.message = Some((false, failed(&error))),
        }
    }

    /// How far the view reaches: the file, or a longer compared file, so
    /// its extra tail can be shown and stepped through too.
    fn extent(&self) -> u64 {
        let other = self.compared.as_ref().map_or(0, |c| c.source.len());
        self.document.len().max(other)
    }

    fn go_to(&mut self, offset: u64) {
        let last = self.extent().saturating_sub(1);
        self.start = offset.min(last) / diff::ROW as u64 * diff::ROW as u64;
        self.search_from = self.start;
        self.scroll = true;
    }

    fn edited(&mut self) {
        self.revision += 1;
        self.working_sums = None;
        self.view = None;
    }

    /// The section on screen, read when it moved or the bytes changed.
    fn view(&mut self) -> Result<&View, HexError> {
        let stale = self
            .view
            .as_ref()
            .is_none_or(|view| view.start != self.start || view.revision != self.revision);
        if stale {
            // Past this file's end (in a longer compared file) it has no bytes.
            let (edited, original) = if self.start < self.document.len() {
                (
                    self.document.read(self.start, VIEW_BYTES)?,
                    self.document.read_original(self.start, VIEW_BYTES)?,
                )
            } else {
                (Vec::new(), Vec::new())
            };
            let changed = differing_rows(&edited, &original);
            let other = match &self.compared {
                Some(compared) => {
                    let length = compared
                        .source
                        .len()
                        .saturating_sub(self.start)
                        .min(VIEW_BYTES as u64) as usize;
                    let mut bytes = vec![0; length];
                    compared.source.read_at(self.start, &mut bytes)?;
                    let rows = differing_rows(&edited, &bytes);
                    Some((bytes, rows))
                }
                None => None,
            };
            self.view = Some(View {
                start: self.start,
                revision: self.revision,
                edited,
                changed,
                other,
            });
        }
        Ok(self.view.as_ref().expect("just read"))
    }

    /// Worked out once per revision (only edited pages are read).
    fn changes(&mut self) -> Result<StreamDiff, HexError> {
        if self.changes.as_ref().map(|(revision, _)| *revision) != Some(self.revision) {
            self.changes = Some((self.revision, self.document.changes()?));
        }
        Ok(self.changes.as_ref().expect("just worked out").1.clone())
    }

    /// Whether bytes may be changed now; says why not otherwise.
    fn editable(&mut self) -> bool {
        if self.blocked || self.job.is_some() {
            self.message = Some((false, "Wait for the current work to finish.".into()));
            return false;
        }
        true
    }

    fn set(&mut self) {
        if !self.editable() {
            return;
        }
        let (Some(offset), Some(bytes)) = (diff::parse_hex(&self.offset), parse_bytes(&self.bytes))
        else {
            self.message = Some((
                false,
                "Type the offset in hex (for example 1A0) and the bytes as hex pairs (for example \
                 41 42)."
                    .into(),
            ));
            return;
        };
        let Some(document) = Arc::get_mut(&mut self.document) else {
            self.message = Some((false, "Wait for the current work to finish.".into()));
            return;
        };
        match document.set_bytes(offset as u64, &bytes) {
            Ok(()) => {
                self.edited();
                self.go_to(offset as u64);
                self.message = None;
            }
            Err(error) => self.message = Some((false, error.to_string())),
        }
    }

    fn undo(&mut self) {
        if !self.editable() {
            return;
        }
        let Some(document) = Arc::get_mut(&mut self.document) else {
            return;
        };
        match document.undo() {
            Ok(true) => self.edited(),
            Ok(false) => {}
            Err(error) => self.message = Some((false, error.to_string())),
        }
    }

    fn revert(&mut self) {
        if !self.editable() {
            return;
        }
        if let Some(document) = Arc::get_mut(&mut self.document) {
            document.revert_all();
            self.edited();
        }
    }

    fn find(&mut self, ctx: &egui::Context, text: bool) {
        let pattern = if text {
            Some(self.find.as_bytes().to_vec()).filter(|bytes| !bytes.is_empty())
        } else {
            parse_bytes(&self.find)
        };
        let Some(pattern) = pattern else {
            self.message = Some((
                false,
                "Type the bytes to find as hex pairs (for example 53 45 47 41), or text.".into(),
            ));
            return;
        };
        let from = self.search_from;
        self.start_job(ctx, "Searching…", move |document, progress| {
            Done::Found(from, document.find(&pattern, from, progress))
        });
    }

    fn compare_with(&mut self, ctx: &egui::Context, path: PathBuf) {
        let trusted = self.trusted.clone();
        self.start_job(ctx, "Comparing…", move |document, progress| {
            let result = FileSource::open(&path, &trusted).and_then(|other| {
                let diff = document.compare(&other, progress)?;
                Ok((Box::new(other), diff))
            });
            Done::Compared(path, result)
        });
    }

    fn sums(&mut self, ctx: &egui::Context, original: bool) {
        self.start_job(
            ctx,
            "Working out checksums…",
            move |document, progress| {
                Done::Summed(original, document.checksums(original, progress))
            },
        );
    }

    fn write(&mut self, ctx: &egui::Context, destination: PathBuf, patch: Option<PatchKind>) {
        let revision = self.revision;
        self.start_job(ctx, "Writing a new file…", move |document, progress| {
            let result = match patch {
                Some(kind) => document.export_patch(kind, &destination, progress),
                None => document.save_copy(&destination, progress),
            };
            Done::Wrote(
                revision,
                result
                    .map(|()| format!("Created {}.", destination.display()))
                    .map_err(|error| failed(&error)),
            )
        });
    }

    /// The next listed difference after the section's first row.
    fn next_difference(&self) -> Option<u64> {
        let compared = self
            .compared
            .as_ref()
            .filter(|c| c.revision == self.revision)?;
        let after = self.start + diff::ROW as u64;
        compared
            .diff
            .ranges
            .iter()
            .find(|range| range.end > after)
            .map(|range| range.start.max(after))
    }
}

fn failed(error: &HexError) -> String {
    format!("Nothing was kept: {error}.")
}

/// Rows (of the section) where the two differ; a row past the end of the
/// shorter one differs.
fn differing_rows(left: &[u8], right: &[u8]) -> Vec<usize> {
    let rows = left.len().max(right.len()).div_ceil(diff::ROW);
    (0..rows)
        .filter(|row| {
            let span = row * diff::ROW..(row + 1) * diff::ROW;
            left.get(span.start..span.end.min(left.len()))
                != right.get(span.start..span.end.min(right.len()))
        })
        .collect()
}

fn suggested_name(path: Option<&Path>, suffix: &str) -> String {
    let stem = path
        .and_then(Path::file_stem)
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "edited".into());
    format!("{stem}{suffix}")
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

/// `page_busy`: the page is doing other work (opening another file) that
/// will replace this document, so editing is off until it is done.
pub(super) fn show(ui: &mut egui::Ui, large: &mut Large, page_busy: bool) {
    let ctx = ui.ctx().clone();
    large.poll();
    large.blocked = page_busy;
    let idle = large.job.is_none() && !page_busy;
    if let Some(job) = &large.job {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(job.what);
            if let Some(fraction) = job.progress.fraction() {
                ui.add(
                    egui::ProgressBar::new(fraction)
                        .desired_width(200.0)
                        .show_percentage(),
                );
            }
            if action_button(ui, "Stop", ActionStyle::Quiet, true).clicked() {
                job.progress.cancel();
            }
        });
    }
    if let Some((ok, text)) = &large.message {
        if *ok {
            banner(ui, "Done", text, StatusTone::Success);
        } else {
            banner(ui, "Not done", text, StatusTone::Blocked);
        }
    }
    if let Some(note) = large.document.note() {
        banner(ui, "About this file", note, StatusTone::Warning);
    }
    let changes = match large.changes() {
        Ok(changes) => changes,
        Err(error) => {
            banner(
                ui,
                "Cannot show the file",
                &error.to_string(),
                StatusTone::Blocked,
            );
            return;
        }
    };
    let length = large.document.len();
    let mut actions = Actions::default();
    card(ui, |ui| {
        if let Some(source) = large.document.source() {
            ui.strong(source.display().to_string());
        }
        ui.horizontal_wrapped(|ui| {
            status_badge(
                ui,
                format!("{length} bytes ({})", mib(length)),
                StatusTone::Info,
            );
            status_badge(ui, "Large file: shown in sections", StatusTone::Info);
            if changes.differing == 0 {
                status_badge(ui, "Unchanged", StatusTone::Success);
            } else {
                status_badge(
                    ui,
                    format!(
                        "{} byte(s) changed in {}{} place(s)",
                        changes.differing,
                        changes.ranges.len(),
                        if changes.truncated { "+" } else { "" }
                    ),
                    StatusTone::Warning,
                );
            }
        });
        ui.label(format!(
            "The file is read a section at a time and never changed. Changes are kept in memory, \
             up to {} of changed bytes.",
            mib(MAX_OVERLAY_BYTES as u64)
        ));
        if let Some(sums) = &large.original_sums {
            super::hex_workshop::sums_grid(ui, "hex_large_original_sums", "Original", sums);
        }
        if let Some(sums) = &large.working_sums {
            super::hex_workshop::sums_grid(ui, "hex_large_working_sums", "Edited copy", sums);
        }
        ui.horizontal_wrapped(|ui| {
            let can = idle && large.original_sums.is_none();
            if action_button(ui, "Checksums of the original", ActionStyle::Quiet, can).clicked() {
                actions.sums = Some(true);
            }
            let can = idle && changes.differing > 0 && large.working_sums.is_none();
            if action_button(ui, "Checksums of the edited copy", ActionStyle::Quiet, can).clicked()
            {
                actions.sums = Some(false);
            }
        });
    });
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label("Offset");
            ui.add(egui::TextEdit::singleline(&mut large.offset).desired_width(110.0));
            if action_button(ui, "Go to", ActionStyle::Quiet, true).clicked() {
                actions.go_to = true;
            }
            ui.label("Bytes");
            ui.add(egui::TextEdit::singleline(&mut large.bytes).desired_width(180.0));
            if action_button(ui, "Change", ActionStyle::Secondary, idle).clicked() {
                actions.set = true;
            }
            let can_undo = idle && large.document.can_undo();
            if action_button(ui, "Undo", ActionStyle::Quiet, can_undo).clicked() {
                actions.undo = true;
            }
            let can_revert = idle && changes.differing > 0;
            if action_button(ui, "Revert all", ActionStyle::Quiet, can_revert).clicked() {
                actions.revert = true;
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Find");
            ui.add(egui::TextEdit::singleline(&mut large.find).desired_width(200.0));
            if action_button(ui, "Find hex", ActionStyle::Quiet, idle).clicked() {
                actions.find = Some(false);
            }
            if action_button(ui, "Find text", ActionStyle::Quiet, idle).clicked() {
                actions.find = Some(true);
            }
        });
        let extent = large.extent();
        ui.horizontal_wrapped(|ui| {
            let step = VIEW_BYTES as u64;
            if action_button(ui, "Start", ActionStyle::Quiet, large.start > 0).clicked() {
                actions.move_to = Some(0);
            }
            if action_button(ui, "Previous section", ActionStyle::Quiet, large.start > 0).clicked()
            {
                actions.move_to = Some(large.start.saturating_sub(step));
            }
            let more = large.start + step < extent;
            if action_button(ui, "Next section", ActionStyle::Quiet, more).clicked() {
                actions.move_to = Some(large.start + step);
            }
            if action_button(ui, "End", ActionStyle::Quiet, more).clicked() {
                actions.move_to = Some(extent.saturating_sub(step));
            }
            ui.label(format!(
                "Showing {:X}–{:X} · 2048-byte sector {} · 2352-byte sector {}",
                large.start,
                (large.start + step).min(extent).saturating_sub(1),
                large.start / 2048,
                large.start / 2352
            ));
        });
        if large.document.history_trimmed() {
            ui.label("Undo keeps the most recent 16 MiB of changes; older ones stay.");
        }
        let start = large.start;
        let compared = large.compared.is_some();
        let scroll = large.scroll.then_some(0);
        match large.view() {
            Ok(view) if !compared => {
                ui.label("Changed rows are highlighted. The original file is never changed.");
                super::hex_view::rows_from(
                    ui,
                    start,
                    &view.edited,
                    "hex_large_rows",
                    &view.changed,
                    scroll,
                );
            }
            Ok(_) => {}
            Err(error) => banner(
                ui,
                "Cannot read here",
                &error.to_string(),
                StatusTone::Blocked,
            ),
        }
    });
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let can_write = idle && changes.differing > 0;
            let source = large.document.source();
            if action_button(ui, "Save a copy…", ActionStyle::Primary, can_write).clicked() {
                actions.write = rfd::FileDialog::new()
                    .set_title("Save the edited copy as a new file")
                    .set_file_name(suggested_name(source, "-edited.bin"))
                    .save_file()
                    .map(|path| (path, None));
            }
            for kind in [PatchKind::Bps, PatchKind::Ips] {
                let possible = kind == PatchKind::Bps || length <= IPS_LIMIT;
                let label = format!("Export {} patch…", kind.extension().to_uppercase());
                if action_button(ui, label, ActionStyle::Secondary, can_write && possible).clicked()
                {
                    actions.write = rfd::FileDialog::new()
                        .set_title("Export the changes as a patch")
                        .set_file_name(suggested_name(source, &format!(".{}", kind.extension())))
                        .save_file()
                        .map(|path| (path, Some(kind)));
                }
            }
            if action_button(ui, "Compare with another file…", ActionStyle::Quiet, idle).clicked()
            {
                actions.compare = rfd::FileDialog::new()
                    .set_title("Choose a file to compare with")
                    .pick_file();
            }
        });
        ui.label(
            "A copy or patch is always a new file; an existing file is never replaced. BPS patches \
             cover files up to 4 GiB. IPS cannot reach past 16 MiB, so it is offered only for \
             smaller files. xdelta export is not available yet: save a copy and use xdelta3 on it.",
        );
    });
    if large.compared.is_some() {
        let start = large.start;
        let scroll = large.scroll.then_some(0);
        let next = large.next_difference();
        card(ui, |ui| {
            if let Some(compared) = &large.compared {
                let diff = &compared.diff;
                if compared.revision != large.revision {
                    ui.label(format!(
                        "Compared with {}. You changed bytes since then, so the count and Next \
                         difference are out of date: compare again to update them.",
                        compared.path.display()
                    ));
                    if action_button(ui, "Compare again", ActionStyle::Secondary, idle).clicked() {
                        actions.compare = Some(compared.path.clone());
                    }
                } else {
                    ui.label(format!(
                        "Compared with {} ({} bytes): {} byte(s) differ.",
                        compared.path.display(),
                        diff.right_len,
                        diff.differing
                    ));
                }
                if diff.truncated {
                    ui.label(format!(
                        "Only the first {MAX_LISTED_RANGES} places are listed for Next difference."
                    ));
                }
            }
            ui.horizontal_wrapped(|ui| {
                if action_button(ui, "Next difference", ActionStyle::Quiet, next.is_some())
                    .clicked()
                {
                    actions.move_to = next;
                }
                if action_button(ui, "Stop comparing", ActionStyle::Quiet, true).clicked() {
                    actions.forget_comparison = true;
                }
            });
            if let Ok(view) = large.view()
                && let Some((other, rows)) = &view.other
            {
                ui.columns(2, |columns| {
                    columns[0].strong("This file");
                    super::hex_view::rows_from(
                        &mut columns[0],
                        start,
                        &view.edited,
                        "hex_large_left",
                        rows,
                        scroll,
                    );
                    columns[1].strong("The other file");
                    super::hex_view::rows_from(
                        &mut columns[1],
                        start,
                        other,
                        "hex_large_right",
                        rows,
                        scroll,
                    );
                });
            }
        });
    }
    large.scroll = false;
    actions.apply(large, &ctx);
}

/// What the person asked for this frame, applied once the page is drawn.
#[derive(Default)]
struct Actions {
    go_to: bool,
    move_to: Option<u64>,
    set: bool,
    undo: bool,
    revert: bool,
    find: Option<bool>,
    sums: Option<bool>,
    compare: Option<PathBuf>,
    forget_comparison: bool,
    write: Option<(PathBuf, Option<PatchKind>)>,
}

impl Actions {
    fn apply(self, large: &mut Large, ctx: &egui::Context) {
        if self.go_to {
            match diff::parse_hex(&large.offset) {
                Some(offset) if (offset as u64) < large.document.len() => {
                    large.go_to(offset as u64)
                }
                _ => {
                    large.message = Some((
                        false,
                        "Type an offset inside the file, in hex (for example 1A0).".into(),
                    ))
                }
            }
        }
        if let Some(offset) = self.move_to {
            large.go_to(offset);
        }
        if self.set {
            large.set();
        }
        if self.undo {
            large.undo();
        }
        if self.revert {
            large.revert();
        }
        if self.forget_comparison {
            large.compared = None;
            large.view = None;
        }
        if let Some(text) = self.find {
            large.find(ctx, text);
        }
        if let Some(original) = self.sums {
            large.sums(ctx, original);
        }
        if let Some(path) = self.compare {
            large.compare_with(ctx, path);
        }
        if let Some((path, patch)) = self.write {
            large.write(ctx, path, patch);
        }
    }
}

#[cfg(test)]
#[path = "hex_workshop_large_tests.rs"]
mod tests;
