//! "ZIPs and loose files": the same game stored as a zip and unpacked. Core
//! decides every match; this file schedules the check and explains the result.
//! It only reports: nothing here chooses, moves or deletes a copy.
use super::{
    App, Route, Section,
    activity::CancelPolicy,
    backend::Command,
    duplicates_page::SET_NAMED_SYSTEMS,
    equivalent_duplicates::bytes,
    job_card::count,
    library::{Game, UNKNOWN_PLATFORM},
};
use crate::ui::theme;
use archivefs_core::repair::archive_loose_duplicate::{ArchiveLooseOutcome, NameAgreement};
use archivefs_core::repair::archive_loose_scan::{
    ArchiveLooseCandidate, ArchiveLooseMatch, ArchiveLooseScanReport, scan_archive_loose_copies,
};
use eframe::egui::{self, RichText};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub(super) const TITLE: &str = "Comparing ZIPs with loose files";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Show {
    #[default]
    Same,
    Labels,
    Title,
    Other,
}

impl Show {
    const ALL: [Show; 4] = [Show::Same, Show::Labels, Show::Title, Show::Other];
    fn label(self) -> &'static str {
        match self {
            Self::Same => "Same game",
            Self::Labels => "Different label",
            Self::Title => "Different title",
            Self::Other => "Other system or type",
        }
    }
    fn of(found: &ArchiveLooseMatch) -> Self {
        match found.result.names {
            NameAgreement::DifferentLabels => Self::Labels,
            NameAgreement::DifferentTitle => Self::Title,
            NameAgreement::SameName if found.is_potentially_redundant() => Self::Same,
            NameAgreement::SameName => Self::Other,
        }
    }
    fn why(self) -> &'static str {
        match self {
            Self::Same => {
                "The ZIP holds exactly this file, the names state the same release, and both are listed under the same system."
            }
            Self::Labels => {
                "The contents are identical, but the names are labelled differently: another region, revision, language or release. They are kept apart and not counted."
            }
            Self::Title => {
                "The contents are identical, but the names are written differently, which can mean different titles. They are kept apart and not counted."
            }
            Self::Other => {
                "The contents and names agree, but the copies are listed under different systems, a system is not known, or the file types differ. They are not counted."
            }
        }
    }
}

/// A report with what the page shows of it, worked out once: the page is drawn
/// many times a second and a report can be large.
pub(super) struct Shown {
    report: ArchiveLooseScanReport,
    /// Positions in the report's matches, by [`Show`].
    groups: [Vec<usize>; 4],
    saving: (u64, u64),
}

impl From<ArchiveLooseScanReport> for Shown {
    fn from(report: ArchiveLooseScanReport) -> Self {
        let mut groups: [Vec<usize>; 4] = Default::default();
        for (index, found) in report.matches.iter().enumerate() {
            groups[Show::of(found) as usize].push(index);
        }
        Self {
            groups,
            saving: report.potential_bytes(),
            report,
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    pub shown: Option<Shown>,
    pub job: Option<u64>,
    pub error: Option<String>,
    show: Show,
    page: usize,
}

/// The library files worth comparing. Arcade sets depend on each other by
/// name and preservation recordings are always kept, so neither is offered.
fn candidates(games: &[Game]) -> Vec<ArchiveLooseCandidate> {
    games
        .iter()
        .filter(|game| {
            !game.is_preservation_only()
                && !SET_NAMED_SYSTEMS.contains(&game.platform.as_str())
                && game.archive.last_verified_missing_at.is_none()
        })
        .map(|game| ArchiveLooseCandidate {
            path: game.archive.absolute_path.clone(),
            system: (game.platform != UNKNOWN_PLATFORM).then(|| game.platform.clone()),
            saved: game
                .saved_hashes
                .as_ref()
                .and_then(|hashes| Some((hashes.size_bytes?, hashes.crc32.clone()?))),
        })
        .collect()
}

pub(super) fn scan(
    files: &[ArchiveLooseCandidate],
    cancel: &AtomicBool,
    progress: &mut archivefs_core::job_progress::ProgressReporter<'_>,
) -> Result<ArchiveLooseScanReport, String> {
    scan_archive_loose_copies(files, cancel, progress)
        .map_err(|_| super::activity::CANCELLED.to_string())
}

impl App {
    fn start_zip_loose_scan(&mut self) {
        if self.equiv.zips.job.is_some() {
            return;
        }
        let id = self.activity.queue_with(
            TITLE,
            Route::Section(Section::Duplicates),
            CancelPolicy::SafeNow,
        );
        let cancel = self.job_cancel_flag(id);
        self.equiv.zips = State {
            job: Some(id),
            ..State::default()
        };
        let files = candidates(&self.library.games);
        if !self.send(id, Command::ZipLooseScan { files, cancel }) {
            self.equiv.zips.job = None;
        }
    }

    pub(super) fn zip_loose_scan_done(&mut self, id: u64, report: ArchiveLooseScanReport) {
        // One that was dropped since describes files as they were.
        if self.equiv.zips.job == Some(id) {
            self.equiv.zips.job = None;
            self.equiv.zips.shown = Some(report.into());
        }
    }

    pub(super) fn zip_loose_scan_failed(&mut self, id: u64, error: &str) {
        if self.equiv.zips.job == Some(id) {
            self.equiv.zips.job = None;
            self.equiv.zips.error =
                (error != super::activity::CANCELLED).then(|| error.to_string());
        }
    }

    /// Files moved or the library changed: neither a result nor a check that
    /// is still running describes them any more.
    pub(super) fn forget_zip_loose_results(&mut self) {
        if let Some(job) = self
            .equiv
            .zips
            .job
            .and_then(|id| self.activity.jobs.get(&id))
        {
            job.request_cancel();
        }
        self.equiv.zips = State::default();
    }

    /// The check's button, beside the other "different format" checks.
    pub(super) fn zip_loose_button(&mut self, ui: &mut egui::Ui) {
        let idle = self.equiv.zips.job.is_none();
        let button = ui.add_enabled(idle, egui::Button::new("Check ZIPs and loose files"));
        if button.clicked() {
            self.start_zip_loose_scan();
        }
    }

    /// A running check or its result; nothing before the first check.
    pub(super) fn zip_loose_section(&mut self, ui: &mut egui::Ui) {
        let running = self
            .equiv
            .zips
            .job
            .and_then(|id| self.activity.jobs.get(&id))
            .filter(|job| job.active());
        if running.is_none() && self.equiv.zips.shown.is_none() && self.equiv.zips.error.is_none() {
            return;
        }
        ui.separator();
        ui.strong("Results: ZIPs and loose files");
        ui.label("Every match is proven by reading both copies completely. This only reports: nothing is moved or deleted, and no copy is chosen for you.");
        if let Some(job) = running {
            ui.label("A large library can take a long time; you can keep browsing or cancel.");
            if super::job_card::show(ui, job, false).cancel {
                job.request_cancel();
            }
            return;
        }
        if let Some(error) = &self.equiv.zips.error {
            ui.colored_label(
                theme::warning(ui),
                "The check could not finish. Nothing was changed; you can try again.",
            );
            crate::ui::components::technical_details(ui, "zip_loose_error", |ui| {
                ui.label(error);
            });
        }
        zip_loose_results(ui, &mut self.equiv.zips);
    }
}

fn zip_loose_results(ui: &mut egui::Ui, state: &mut State) {
    let Some(Shown {
        report,
        groups,
        saving: (zips, loose),
    }) = &state.shown
    else {
        return;
    };
    ui.label(format!(
        "{} ZIPs and {} loose cartridge files found · {} pairs compared completely",
        count(report.zips_examined as u64),
        count(report.loose_examined as u64),
        count(report.compared as u64),
    ));
    if !groups[Show::Same as usize].is_empty() {
        ui.strong(format!(
            "Possible saving: {} if you kept only the loose files, or {} if you kept only the ZIPs. It is one or the other, never both.",
            bytes(*zips),
            bytes(*loose)
        ));
        ui.label(
            RichText::new("Counts only the \u{201c}Same game\u{201d} matches, as they were at this check. A published library, playlist or link may still use one of these files. EmuWiz does not move or remove any of them.")
                .color(theme::muted(ui)),
        );
    }
    let left_out = [
        (
            report.zips_with_other_contents,
            "ZIPs not holding exactly one plain file",
        ),
        (
            report.left_alone,
            "files outside this computer's own disks, or links",
        ),
        (
            report.unreadable,
            "files that were missing, changed or could not be read",
        ),
        (
            report.too_many_copies,
            "pairs not compared, because one game has very many copies",
        ),
        (
            report.undecided.len(),
            "pairs that looked alike but were not proven the same",
        ),
    ];
    let left_out: Vec<String> = left_out
        .iter()
        .filter(|(number, _)| *number > 0)
        .map(|(number, what)| format!("{} {what}", count(*number as u64)))
        .collect();
    if !left_out.is_empty() {
        ui.label(format!("Not matched: {}", left_out.join(" · ")));
    }
    if report.matches.is_empty() {
        ui.label("No match was proven among the cartridge files that could be checked.");
    }
    if !report.undecided.is_empty() {
        ui.collapsing("Pairs that were not proven the same", |ui| {
            for result in report
                .undecided
                .iter()
                .take(super::duplicates_page::PAGE_SIZE)
            {
                ui.label(format!(
                    "{} and {}: {}",
                    result.pair.archive.path.display(),
                    result.pair.loose.path.display(),
                    match &result.outcome {
                        ArchiveLooseOutcome::Unresolved { reason, .. } => reason,
                        _ => "the contents differ",
                    }
                ));
            }
            if report.undecided.len() > super::duplicates_page::PAGE_SIZE {
                ui.label("Only the first ones are listed.");
            }
        });
    }
    if report.matches.is_empty() {
        return;
    }
    let before = state.show;
    ui.horizontal_wrapped(|ui| {
        for show in Show::ALL {
            let number = groups[show as usize].len() as u64;
            let text = format!("{} ({})", show.label(), count(number));
            ui.selectable_value(&mut state.show, show, text);
        }
    });
    if state.show != before {
        state.page = 0;
    }
    ui.label(state.show.why());
    let rows = &groups[state.show as usize];
    const PAGE: usize = super::duplicates_page::PAGE_SIZE;
    for found in rows
        .iter()
        .skip(state.page * PAGE)
        .take(PAGE)
        .filter_map(|index| report.matches.get(*index))
    {
        let pair = &found.result.pair;
        ui.push_id(("zip-loose", &pair.archive.path, &pair.loose.path), |ui| {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                zip_loose_card(ui, found);
            });
        });
    }
    if let Some(page) = super::duplicates_page::pager(ui, state.page, rows.len(), "pairs") {
        state.page = page;
    }
}

fn zip_loose_card(ui: &mut egui::Ui, found: &ArchiveLooseMatch) {
    let pair = &found.result.pair;
    let name = |path: &Path| {
        path.file_stem().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    };
    let title = name(&pair.archive.path);
    ui.strong(match name(&pair.loose.path) {
        other if other == title => title,
        other => format!("{title}  /  {other}"),
    });
    for (kind, path, size, system) in [
        (
            "ZIP",
            &pair.archive.path,
            pair.archive.size_bytes,
            &found.archive_system,
        ),
        (
            "Loose file",
            &pair.loose.path,
            pair.loose.size_bytes,
            &found.loose_system,
        ),
    ] {
        let system = system.as_deref().unwrap_or(UNKNOWN_PLATFORM);
        ui.label(format!(
            "{kind} · {system} · {} · {}",
            bytes(size),
            path.display()
        ));
    }
    let member = found.result.member.as_deref();
    if let Some(inside) =
        member.filter(|inside| name(Path::new(inside)) != name(&pair.archive.path))
    {
        ui.label(format!("The file inside the ZIP is named {inside}"));
    }
    ui.collapsing("Details", |ui| {
        if let Some(member) = member {
            ui.label(format!("File inside the ZIP: {member}"));
        }
        if let ArchiveLooseOutcome::SameContents { sha256, size_bytes } = &found.result.outcome {
            ui.label(format!(
                "{size_bytes} bytes, read completely from both copies"
            ));
            ui.monospace(format!("SHA-256 {sha256}"));
        }
    });
}

#[cfg(test)]
mod tests;
