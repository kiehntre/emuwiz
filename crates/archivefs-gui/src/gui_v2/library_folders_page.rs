//! "Your game folders": the page behind Rescan Library, Add New Folder and
//! Manage Existing Folders. Each folder shows how many games it holds, whether
//! it can be reached now (a drive that is not plugged in is said so plainly),
//! and when it was last scanned, with a rescan for that folder alone.
//!
//! Everything reuses what exists: the configured source list, the scan engine
//! (`load(true)` for all folders, `scan_source_folder_default` for one) and
//! the bounded availability probe. The work runs on the existing background
//! jobs, so the window stays responsive and a stuck drive cannot freeze it. No
//! game file is moved, copied or changed.

use std::path::PathBuf;

use archivefs_core::library_actions::{self, FolderOverview, FolderReach, RescanReport};
use eframe::egui;

use super::activity::CancelPolicy;
use super::backend::Command;
use super::quick_actions::QuickTarget;
use super::{App, Route};

#[derive(Default)]
pub(super) struct State {
    pub job: Option<u64>,
    pub loaded: bool,
    pub folders: Vec<FolderOverview>,
    /// What the last single-folder rescan or add found.
    pub report: Option<(String, RescanReport)>,
    pub error: Option<String>,
}

/// What the background job does.
#[derive(Debug, Clone)]
pub(super) enum FolderAction {
    /// Read each folder's count, reach and last scan time.
    Load,
    /// Rescan one folder, then read the list again.
    Rescan(PathBuf),
    /// Add `folder` as a game folder, scan it, then read the list again.
    Add(PathBuf),
}

/// What the job found.
#[derive(Debug, Clone)]
pub(super) struct LibraryFolders {
    pub folders: Vec<FolderOverview>,
    pub report: Option<(String, RescanReport)>,
}

/// Runs `action`. Reads the configured sources and the library read-only,
/// except that Add and Rescan write what a scan always writes.
pub(super) fn run(action: &FolderAction) -> Result<LibraryFolders, String> {
    let mut report = None;
    match action {
        FolderAction::Load => {}
        FolderAction::Rescan(folder) => {
            let summary = archivefs_core::scan_source_folder_default(folder)
                .map_err(|error| error.to_string())?;
            report = Some((
                folder.display().to_string(),
                RescanReport::from_summary(&summary, None),
            ));
        }
        FolderAction::Add(folder) => {
            let added = archivefs_core::add_source_folder_default(folder)
                .map_err(|error| error.to_string())?;
            let summary = archivefs_core::scan_source_folder_default(&added.path)
                .map_err(|error| error.to_string())?;
            report = Some((
                added.path.display().to_string(),
                RescanReport::from_summary(&summary, None),
            ));
        }
    }
    let sources =
        archivefs_core::load_source_folder_configs_default().map_err(|error| error.to_string())?;
    let database = archivefs_core::default_database_path().map_err(|error| error.to_string())?;
    let folders = library_actions::manage_folders(
        &sources,
        &database,
        &archivefs_core::source_availability::SourceProber::live(),
    )
    .map_err(|error| error.to_string())?;
    Ok(LibraryFolders { folders, report })
}

fn reach_text(reach: &FolderReach) -> &'static str {
    match reach {
        FolderReach::Available => "Connected",
        FolderReach::NotThere => {
            "Not connected: plug in the drive or check the folder is still there"
        }
        FolderReach::NotAnswering => "Not answering: the drive or share is not responding",
        FolderReach::NotChecked => "Not checked yet",
    }
}

impl App {
    /// What the Home and Library quick buttons do beyond opening a page.
    pub(super) fn quick_target(&mut self, target: QuickTarget) {
        match target {
            QuickTarget::Route(route) => self.go(route),
            // One click: the same scan as before, with its progress and Cancel
            // in Activity; the page shows what it found.
            QuickTarget::Rescan => {
                self.go(Route::LibraryFolders);
                self.load(true);
            }
            QuickTarget::AddFolder => {
                self.go(Route::LibraryFolders);
                self.pick_and_add_folder();
            }
            QuickTarget::Pending(_) => {}
        }
    }

    /// The person picks a folder (the system's own dialog, which only waits
    /// for their choice); EmuWiz adds it as a game folder and scans it.
    fn pick_and_add_folder(&mut self) {
        let Some(folder) = rfd::FileDialog::new()
            .set_title("Choose a folder that holds your games")
            .pick_folder()
        else {
            return;
        };
        self.start_library_folders(FolderAction::Add(folder));
    }

    fn start_library_folders(&mut self, action: FolderAction) {
        if self.library_folders.job.is_some() {
            return;
        }
        let label = match &action {
            FolderAction::Load => "Reading your game folders".to_string(),
            FolderAction::Rescan(folder) => format!("Scanning {}", folder.display()),
            FolderAction::Add(folder) => format!("Adding and scanning {}", folder.display()),
        };
        let job =
            self.activity
                .queue_with(&label, Route::LibraryFolders, CancelPolicy::NotCancellable);
        self.library_folders.job = Some(job);
        self.library_folders.error = None;
        self.send(job, Command::LibraryFolders { action });
    }

    pub(super) fn finish_library_folders(&mut self, result: Result<LibraryFolders, String>) {
        let state = &mut self.library_folders;
        state.job = None;
        state.loaded = true;
        match result {
            Ok(found) => {
                let scanned = found.report.is_some();
                state.folders = found.folders;
                if found.report.is_some() {
                    state.report = found.report;
                }
                if scanned {
                    // New games may have appeared: read the library again.
                    self.load(false);
                }
            }
            Err(error) => state.error = Some(error),
        }
    }

    pub(super) fn library_folders_page(&mut self, ui: &mut egui::Ui) {
        if !self.library_folders.loaded && self.library_folders.job.is_none() {
            self.start_library_folders(FolderAction::Load);
        }
        crate::ui::components::page_header_with_icon(
            ui,
            crate::ui::icons::SOURCES,
            "Your game folders",
            "EmuWiz looks for games in these folders. Add a folder, rescan one, or rescan them all.",
        );
        ui.add_space(8.0);
        let busy = self.library_folders.job.is_some() || self.load_job.is_some();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new("Rescan Library"))
                .on_hover_text("Look for new and changed games in all your folders")
                .clicked()
            {
                self.quick_target(QuickTarget::Rescan);
            }
            if ui
                .add_enabled(!busy, egui::Button::new("Add New Folder"))
                .on_hover_text("Pick a folder; EmuWiz adds it and scans it")
                .clicked()
            {
                self.quick_target(QuickTarget::AddFolder);
            }
        });
        if let Some(error) = &self.library_folders.error {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
        if let Some((folder, report)) = &self.library_folders.report {
            ui.add_space(8.0);
            ui.strong(format!("{}: {}", folder, report.headline()));
            for line in report.lines() {
                ui.label(line);
            }
        }
        ui.add_space(12.0);
        if self.library_folders.folders.is_empty() && self.library_folders.loaded {
            ui.label("No game folders yet. Use Add New Folder to choose where your games are.");
        }
        let mut rescan = None;
        for folder in &self.library_folders.folders {
            ui.group(|ui| {
                ui.strong(folder.path.display().to_string());
                ui.label(match folder.games {
                    Some(games) => format!("{games} games"),
                    None => "Not scanned yet".to_string(),
                });
                ui.label(reach_text(&folder.reach));
                ui.label(match &folder.last_scan_at {
                    Some(when) => format!("Last scanned {when}"),
                    None => "Never scanned".to_string(),
                });
                if let Some(problem) = &folder.last_scan_problem {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("The last scan had a problem: {problem}"),
                    );
                }
                let can = !busy && matches!(folder.reach, FolderReach::Available);
                if ui
                    .add_enabled(can, egui::Button::new("Rescan this folder"))
                    .on_disabled_hover_text("This folder cannot be reached right now")
                    .clicked()
                {
                    rescan = Some(folder.path.clone());
                }
            });
        }
        if let Some(path) = rescan {
            self.start_library_folders(FolderAction::Rescan(path));
        }
    }
}
