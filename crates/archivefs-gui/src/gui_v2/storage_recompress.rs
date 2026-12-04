//! Storage review action: GameCube and Wii ISO to RVZ.
//!
//! Every decision is the core's (`archivefs_core::lossless_recompress`): which
//! files qualify, the sandboxed tool run, the byte-exact round trip, the
//! journaled publication and Undo. This file asks once, runs it on the
//! worker and shows the result. The original is kept unless the user ticks
//! the option to move it to the recoverable folder.
use super::{App, Route, Section, backend::Command, library::SharedLibrary, storage_review::bytes};
use crate::ui::theme;
use archivefs_core::dat::rename_apply::RollbackResult;
use archivefs_core::job_progress::JobProgress;
use archivefs_core::lossless_recompress::{
    RECOMPRESS_QUARANTINE_SUBDIR, RecompressCandidate, RecompressError, RecompressPhase,
    RecompressReceipt, RecompressSourceCleanup, RecompressSourceMode, RecompressTool,
    execute_recompress_with_progress, plan_recompress, preview_recompress, rollback_output_journal,
    rom_converto_candidates, worst_case_tool_time,
};
use archivefs_core::repair::execute::RepairExecutionOptions;
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui::{self, RichText};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub(super) const TITLE: &str = "GameCube and Wii discs can be stored as RVZ";
pub(super) const UNKNOWN_SAVING: &str = "How much space this frees is not known in advance: it depends on the game and can be anything from a few percent to most of the file.";
pub(super) const KEEP_ORIGINAL: &str = "The original is kept. EmuWiz makes an RVZ copy beside it, restores that copy again to prove it is byte-for-byte identical, and only then publishes it. Keeping both frees no space.";
pub(super) const MOVE_ORIGINAL: &str =
    "Move the original to EmuWiz's recoverable folder after the copy is verified";
pub(super) const UNDO_CONFIRM: &str = "EmuWiz will first check that the original is back at its place, moving it back from the recoverable folder if it was moved there. Only then is the RVZ copy removed. If the original cannot be proven, nothing is removed and EmuWiz tells you why.";
const SHOWN: usize = 12;

/// What the storage review found, computed on the worker.
#[derive(Debug, Default)]
pub(super) struct Offer {
    pub candidates: Vec<RecompressCandidate>,
    pub candidate_bytes: u64,
    pub skipped: usize,
    /// The converter, or why it cannot be used.
    pub tool: Option<Result<RecompressTool, String>>,
    /// Where EmuWiz looked for it.
    pub looked: Vec<PathBuf>,
}

pub(super) fn offer(library: &SharedLibrary) -> Offer {
    let paths: Vec<PathBuf> = library
        .games
        .iter()
        .map(|game| PathBuf::from(&game.archive.absolute_path))
        .collect();
    let preview = preview_recompress(&paths);
    if preview.candidates.is_empty() {
        return Offer::default();
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    Offer {
        candidate_bytes: preview.candidate_bytes,
        skipped: preview.skipped.len(),
        candidates: preview.candidates,
        tool: Some(RecompressTool::find(home.as_deref()).map_err(|error| error.to_string())),
        looked: rom_converto_candidates(home.as_deref()),
    }
}

/// Where the journals go and which folders may be written. `None` in a
/// request means EmuWiz's own journal folder and the configured sources.
#[derive(Clone, Debug)]
pub(super) struct Locations {
    pub roots: Vec<PathBuf>,
    pub journal_dir: PathBuf,
}

fn default_locations() -> Result<Locations, String> {
    Ok(Locations {
        roots: archivefs_core::Config::load_default()
            .map(|config| config.source_folders)
            .map_err(|error| error.to_string())?,
        journal_dir: archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
            .map_err(|error| error.to_string())?,
    })
}

#[derive(Clone, Debug)]
pub(super) struct Request {
    pub candidate: RecompressCandidate,
    pub move_original: bool,
    pub tool: RecompressTool,
    pub locations: Option<Locations>,
}

#[derive(Clone, Debug)]
pub(super) struct Done {
    pub receipt: RecompressReceipt,
    pub cleanup: RecompressSourceCleanup,
    pub journal_dir: PathBuf,
    /// The folder the original is moved to, when moving it was asked for.
    pub recoverable: Option<PathBuf>,
}

/// Worker: plan (all refusals come from here, in the core's words), convert,
/// prove, publish. Nothing is published unless the round trip matched.
pub(super) fn run(
    request: &Request,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(JobProgress),
) -> Result<Done, String> {
    let locations = match &request.locations {
        Some(locations) => locations.clone(),
        None => default_locations()?,
    };
    let source = &request.candidate.path;
    let folder = source.parent().ok_or("the file has no folder")?;
    let mode = if request.move_original {
        RecompressSourceMode::QuarantineSource
    } else {
        RecompressSourceMode::KeepSource
    };
    let quarantine_root = match mode {
        RecompressSourceMode::KeepSource => None,
        RecompressSourceMode::QuarantineSource => Some(
            locations
                .roots
                .iter()
                .find(|root| source.starts_with(root))
                .ok_or("The original can only be moved aside for a game inside one of your source folders. Nothing was changed.")?
                .clone(),
        ),
    };
    let plan = plan_recompress(
        source,
        &source.with_extension("rvz"),
        request.candidate.route,
        &request.tool,
        mode,
        None,
    )
    .map_err(explain)?;
    let mut roots = locations.roots.clone();
    roots.push(folder.to_path_buf());
    let options = RepairExecutionOptions {
        trusted: TrustedRoots::from_paths(roots),
        journal_dir: locations.journal_dir.clone(),
        audit_cache: archivefs_core::dat::sources::audit_cache::AuditCacheConfig::Disabled,
    };
    let (receipt, transaction) = execute_recompress_with_progress(
        &plan,
        &options,
        quarantine_root.as_deref(),
        cancel,
        &mut |phase: RecompressPhase| {
            progress(
                JobProgress::new(phase.label(), "steps")
                    .with_total(RecompressPhase::COUNT)
                    .at(phase.step() - 1),
            );
        },
    )
    .map_err(explain)?;
    let recoverable = quarantine_root.map(|root| {
        root.join(RECOMPRESS_QUARANTINE_SUBDIR)
            .join(receipt.source_sha256.get(..16).unwrap_or_default())
    });
    Ok(Done {
        receipt,
        cleanup: transaction.source_cleanup,
        journal_dir: locations.journal_dir,
        recoverable,
    })
}

fn explain(error: RecompressError) -> String {
    match error {
        RecompressError::Cancelled => {
            "Stopped before anything was published. The original was not changed.".into()
        }
        other => format!("{other}. The original was not changed."),
    }
}

/// Worker: Undo through the core, which restores and proves the original
/// before it withdraws the RVZ.
pub(super) fn undo(journal_dir: &Path, id: &str, cancel: &AtomicBool) -> Result<String, String> {
    match rollback_output_journal(journal_dir, id, cancel)?.result {
        RollbackResult::FullyRolledBack => Ok(
            "Undone. The original was verified at its place and the RVZ copy was removed.".into(),
        ),
        other => Err(format!(
            "Undo did not finish; nothing was deleted. Open History for the details. ({other:?})"
        )),
    }
}

pub(super) fn result_lines(done: &Done) -> Vec<String> {
    let receipt = &done.receipt;
    let smaller = bytes(receipt.saved_bytes.max(0) as u64);
    let mut lines = vec![format!(
        "Verified: the RVZ restores to the identical original (original {}, RVZ {}).",
        bytes(receipt.source_bytes),
        bytes(receipt.output_bytes)
    )];
    lines.push(match &done.cleanup {
        // The recoverable folder sits inside the same source folder, so the
        // original still takes its space there: nothing is freed yet.
        RecompressSourceCleanup::Quarantined(_) => format!(
            "The RVZ is {smaller} smaller. The original was moved to EmuWiz's recoverable folder \
             in the same source folder, so it still uses its space until it is removed from \
             there; Undo brings it back."
        ),
        RecompressSourceCleanup::NotRequested => format!(
            "The RVZ is {smaller} smaller. The original was kept, so no space is freed yet."
        ),
        RecompressSourceCleanup::QuarantineFailed {
            detail,
            source_restored: true,
        } => format!(
            "The RVZ is {smaller} smaller, but the original could not be moved and is still in place: {detail}"
        ),
        RecompressSourceCleanup::QuarantineFailed {
            detail,
            source_restored: false,
        } => format!(
            "The RVZ is {smaller} smaller, but moving the original did not finish and it could not be put back. Nothing was deleted: the original may now be in the recoverable folder ({}) instead of its usual place. Use Undo here or in History to move it back. Details: {detail}",
            done.recoverable
                .as_deref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "lossless-recompress, inside the source folder".into())
        ),
    });
    lines.push("Emulator start-up was not tested. Scan the source again to list the RVZ.".into());
    lines
}

#[derive(Clone, Debug)]
pub(super) struct Confirm {
    pub candidate: RecompressCandidate,
    pub move_original: bool,
}

#[derive(Default)]
pub(super) struct State {
    pub confirm: Option<Confirm>,
    pub job: Option<u64>,
    pub undo_job: Option<u64>,
    pub result: Option<Done>,
    pub message: Option<String>,
    pub error: Option<String>,
    /// Tests: journals and writable roots inside a temp folder.
    pub locations: Option<Locations>,
}

fn name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl App {
    fn recompress_cancel_flag(&self, id: u64) -> std::sync::Arc<AtomicBool> {
        self.activity
            .jobs
            .get(&id)
            .and_then(|job| job.cancel.clone())
            .unwrap_or_default()
    }

    /// Starts the one confirmed conversion. Returns false when it cannot.
    pub(super) fn start_recompress(&mut self, tool: RecompressTool) -> bool {
        let state = &mut self.storage.recompress;
        if state.job.is_some() || state.undo_job.is_some() {
            return false;
        }
        let Some(confirm) = state.confirm.take() else {
            return false;
        };
        state.result = None;
        state.message = None;
        state.error = None;
        let locations = state.locations.clone();
        let id = self.activity.queue(
            &format!("Converting {} to RVZ", name(&confirm.candidate.path)),
            Route::Section(Section::Storage),
            true,
        );
        self.storage.recompress.job = Some(id);
        let cancel = self.recompress_cancel_flag(id);
        self.send(
            id,
            Command::Recompress {
                request: Box::new(Request {
                    candidate: confirm.candidate,
                    move_original: confirm.move_original,
                    tool,
                    locations,
                }),
                cancel,
            },
        )
    }

    pub(super) fn recompress_done(&mut self, done: Done) {
        self.storage.recompress.job = None;
        self.storage.recompress.result = Some(done);
        // The conversion wrote journals; History lists them from disk.
        self.reload_history_after_recompress();
    }

    pub(super) fn recompress_undone(&mut self, message: String) {
        self.storage.recompress.undo_job = None;
        self.storage.recompress.result = None;
        self.storage.recompress.message = Some(message);
        self.reload_history_after_recompress();
    }

    /// History reads the journals from disk, so it shows what Undo did.
    fn reload_history_after_recompress(&mut self) {
        self.history_view.built_for = None;
        self.send(0, Command::LoadRepairHistory);
    }

    /// Whether `id` was one of this card's jobs (it then owns the error).
    pub(super) fn recompress_failed(&mut self, id: u64, error: &str) -> bool {
        let state = &mut self.storage.recompress;
        if state.job == Some(id) {
            state.job = None;
        } else if state.undo_job == Some(id) {
            state.undo_job = None;
            state.error = Some(error.to_string());
            self.reload_history_after_recompress();
            return true;
        } else {
            return false;
        }
        state.error = Some(error.to_string());
        true
    }

    fn start_recompress_undo(&mut self) {
        let state = &self.storage.recompress;
        let (Some(done), None, None) = (&state.result, state.job, state.undo_job) else {
            return;
        };
        let (journal_dir, transaction_id) = (
            done.journal_dir.clone(),
            done.receipt.transaction_id.clone(),
        );
        self.start_recompress_undo_for(Some(journal_dir), transaction_id);
    }

    /// Undo of one conversion by its output journal id: from this card, or
    /// from History after a restart (`journal_dir` then is EmuWiz's own).
    pub(super) fn start_recompress_undo_for(
        &mut self,
        journal_dir: Option<PathBuf>,
        transaction_id: String,
    ) {
        let state = &self.storage.recompress;
        if state.job.is_some() || state.undo_job.is_some() {
            return;
        }
        let journal_dir = journal_dir
            .or_else(|| state.locations.as_ref().map(|at| at.journal_dir.clone()))
            .map(Ok)
            .unwrap_or_else(|| {
                archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
                    .map_err(|error| error.to_string())
            });
        let journal_dir = match journal_dir {
            Ok(journal_dir) => journal_dir,
            Err(error) => {
                self.storage.recompress.error = Some(format!(
                    "Undo was not started; nothing was changed. {error}"
                ));
                return;
            }
        };
        let id = self.activity.queue(
            "Undoing the RVZ conversion",
            Route::Section(Section::Storage),
            false,
        );
        self.storage.recompress.undo_job = Some(id);
        self.storage.recompress.error = None;
        self.history_view
            .undo_attempts
            .retain(|_, job| self.activity.jobs.contains_key(job));
        self.history_view
            .undo_attempts
            .insert(transaction_id.clone(), id);
        self.send(
            id,
            Command::RecompressUndo {
                journal_dir,
                transaction_id,
            },
        );
    }

    /// The card on the storage page. Shown only when the review found
    /// GameCube or Wii ISO files on local storage.
    pub(super) fn recompress_card(&mut self, ui: &mut egui::Ui, offer: &Offer) {
        if offer.candidates.is_empty() {
            return;
        }
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(RichText::new(TITLE).strong());
            ui.label(format!(
                "{} disc image(s), {} in total, could be converted. RVZ is lossless: the exact original can always be restored from it.",
                offer.candidates.len(),
                bytes(offer.candidate_bytes)
            ));
            ui.small(UNKNOWN_SAVING);
            if offer.skipped > 0 {
                ui.small(format!(
                    "{} other .iso/.gcm file(s) are not offered (links, archive or network mounts, or not a GameCube or Wii disc).",
                    offer.skipped
                ));
            }
            let tool = match &offer.tool {
                Some(Ok(tool)) => Some(tool.clone()),
                Some(Err(reason)) => {
                    ui.colored_label(
                        theme::warning(ui),
                        "Converting needs the rom-converto command-line tool, and EmuWiz cannot use one on this computer. EmuWiz never installs anything automatically.",
                    );
                    ui.small(format!("Reason: {reason}"));
                    ui.small("EmuWiz looked here:");
                    for path in &offer.looked {
                        ui.small(format!("  {}", path.display()));
                    }
                    None
                }
                None => None,
            };
            self.recompress_status(ui);
            let busy =
                self.storage.recompress.job.is_some() || self.storage.recompress.undo_job.is_some();
            for candidate in offer.candidates.iter().take(SHOWN) {
                ui.push_id(("recompress", &candidate.path), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(name(&candidate.path));
                        ui.small(bytes(candidate.size_bytes));
                        if tool.is_some()
                            && ui
                                .add_enabled(!busy, egui::Button::new("Convert to RVZ…"))
                                .clicked()
                        {
                            self.storage.recompress.confirm = Some(Confirm {
                                candidate: candidate.clone(),
                                move_original: false,
                            });
                        }
                    });
                });
            }
            if offer.candidates.len() > SHOWN {
                ui.small(format!(
                    "…and {} more not listed here.",
                    offer.candidates.len() - SHOWN
                ));
            }
            if let Some(tool) = tool {
                self.recompress_confirm(ui, tool);
            }
        });
    }

    fn recompress_status(&mut self, ui: &mut egui::Ui) {
        if let Some(id) = self.storage.recompress.job {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                let job = self.activity.jobs.get(&id);
                let step = job
                    .and_then(|job| job.progress.as_ref())
                    .map(|progress| {
                        format!(
                            "{} (step {} of {})",
                            progress.phase,
                            progress.completed + 1,
                            RecompressPhase::COUNT
                        )
                    })
                    .unwrap_or_else(|| "Checking the original".into());
                ui.label(format!("{step}… you can keep browsing."));
                if job.is_some_and(|job| job.cancelling()) {
                    ui.small("Stopping after this step.");
                } else if ui.button("Stop after this step").clicked()
                    && let Some(job) = job
                {
                    job.request_cancel();
                }
            });
        }
        if self.storage.recompress.undo_job.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Undoing: checking the original before the RVZ is removed…");
            });
        }
        if let Some(error) = &self.storage.recompress.error {
            ui.colored_label(theme::warning(ui), error);
        }
        if let Some(message) = &self.storage.recompress.message {
            ui.colored_label(theme::success(ui), message);
        }
        let mut undo = false;
        if let Some(done) = &self.storage.recompress.result {
            ui.label(RichText::new(name(&done.receipt.destination)).strong());
            for line in result_lines(done) {
                ui.label(line);
            }
            undo = ui
                .add_enabled(
                    self.storage.recompress.undo_job.is_none(),
                    egui::Button::new("Undo this conversion"),
                )
                .clicked();
        }
        if undo {
            self.start_recompress_undo();
        }
    }

    fn recompress_confirm(&mut self, ui: &mut egui::Ui, tool: RecompressTool) {
        let Some(confirm) = &mut self.storage.recompress.confirm else {
            return;
        };
        let mut start = false;
        let mut close = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(
                RichText::new(format!("Convert {} to RVZ?", name(&confirm.candidate.path)))
                    .strong(),
            );
            ui.label(KEEP_ORIGINAL);
            ui.checkbox(&mut confirm.move_original, MOVE_ORIGINAL);
            if confirm.move_original {
                ui.small("The original is moved, never deleted, and only after the copy is proven. Undo puts it back. This is what frees the space.");
            }
            ui.small(format!(
                "This can take a while for a large disc. EmuWiz stops the tool if it has not finished after about {} minutes; \"Stop\" takes effect between steps, not in the middle of one.",
                worst_case_tool_time(confirm.candidate.size_bytes)
                    .as_secs()
                    .div_ceil(60)
            ));
            ui.small(format!(
                "Needs room for two full copies while it works. Tool: {} ({}), run without network access.",
                tool.version,
                tool.path.display()
            ));
            ui.horizontal(|ui| {
                start = ui
                    .add(
                        egui::Button::new(RichText::new("Convert and verify").strong())
                            .fill(theme::primary_action_fill(ui)),
                    )
                    .clicked();
                close = ui.button("Not now").clicked();
            });
        });
        if start {
            self.start_recompress(tool);
        } else if close {
            self.storage.recompress.confirm = None;
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use archivefs_core::lossless_recompress::{RecompressRoute, sandbox_usable};
    use std::os::unix::fs::PermissionsExt;

    /// rom-converto's argument shape; "compresses" with gzip behind a marker.
    pub(crate) const FAKE_TOOL: &str = r#"#!/bin/sh
set -eu
shift
if [ "$1" = "--version" ]; then echo "rom-converto 0.15.0"; exit 0; fi
op=$3; in=$6; out=$7
[ ! -e "$out" ] || exit 1
case "$op" in
  compress) { printf 'FAKERVZ\n'; gzip -c "$in"; } > "$out" ;;
  decompress) tail -c +9 "$in" | gzip -dc > "$out" ;;
  *) exit 64 ;;
esac
"#;

    pub(crate) struct Fixture {
        pub dir: tempfile::TempDir,
        pub iso: PathBuf,
        pub bytes: Vec<u8>,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("games")).unwrap();
            let iso = dir.path().join("games/Game.iso");
            let mut bytes: Vec<u8> = (0..64 * 1024u32).map(|i| (i % 247) as u8).collect();
            bytes[0x18..0x1c].fill(0);
            bytes[0x1c..0x20].copy_from_slice(&[0xc2, 0x33, 0x9f, 0x3d]);
            std::fs::write(&iso, &bytes).unwrap();
            Self { dir, iso, bytes }
        }
        /// `None` where bubblewrap cannot start (the test then skips).
        pub(crate) fn tool(&self) -> Option<RecompressTool> {
            if !sandbox_usable() {
                eprintln!("bubblewrap cannot start here; skipping");
                return None;
            }
            let path = self.dir.path().join("fake-rom-converto-cli");
            std::fs::write(&path, FAKE_TOOL).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            Some(RecompressTool::probe(&path).unwrap())
        }
        pub(crate) fn locations(&self) -> Locations {
            Locations {
                roots: vec![self.dir.path().join("games")],
                journal_dir: self.dir.path().join("journal"),
            }
        }
        pub(crate) fn candidate(&self) -> RecompressCandidate {
            RecompressCandidate {
                path: self.iso.clone(),
                route: RecompressRoute::GameCubeIsoToRvz,
                size_bytes: self.bytes.len() as u64,
            }
        }
        pub(crate) fn request(&self, tool: RecompressTool, move_original: bool) -> Request {
            Request {
                candidate: self.candidate(),
                move_original,
                tool,
                locations: Some(self.locations()),
            }
        }
        fn games(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.dir.path().join("games"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| !name.starts_with(".emuwiz-recompress-"))
                .collect();
            names.sort();
            names
        }
    }

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn worker_converts_reports_steps_and_undo_restores_in_both_modes() {
        for move_original in [false, true] {
            let fx = Fixture::new();
            let Some(tool) = fx.tool() else { return };
            let mut steps = Vec::new();
            let done = run(
                &fx.request(tool, move_original),
                &never(),
                &mut |progress| {
                    steps.push((progress.completed, progress.total));
                },
            )
            .unwrap();
            assert_eq!(steps.len(), if move_original { 4 } else { 3 });
            assert_eq!(steps[0], (0, Some(4)));
            assert_eq!(done.receipt.source_sha256, done.receipt.restored_sha256);
            let lines = result_lines(&done).join("\n");
            if move_original {
                assert_eq!(fx.games(), ["Game.rvz", "lossless-recompress"]);
                assert!(
                    lines.contains("still uses its space") && lines.contains("Undo brings it back")
                );
                assert!(!lines.contains("Saved "), "{lines}");
            } else {
                assert_eq!(fx.games(), ["Game.iso", "Game.rvz"]);
                assert!(lines.contains("no space is freed yet"));
            }
            let message = undo(&done.journal_dir, &done.receipt.transaction_id, &never()).unwrap();
            assert!(message.starts_with("Undone."));
            assert_eq!(std::fs::read(&fx.iso).unwrap(), fx.bytes);
            assert!(!fx.dir.path().join("games/Game.rvz").exists());
        }
    }

    #[test]
    fn a_failed_move_of_the_original_is_described_as_it_really_is() {
        let fx = Fixture::new();
        let Some(tool) = fx.tool() else { return };
        let mut done = run(&fx.request(tool, true), &never(), &mut |_| {}).unwrap();
        let recoverable = done.recoverable.clone().unwrap();
        assert!(recoverable.join("Game.iso").is_file());
        done.cleanup = RecompressSourceCleanup::QuarantineFailed {
            detail: "disk error".into(),
            source_restored: true,
        };
        let put_back = result_lines(&done).join("\n");
        assert!(
            put_back.contains("is still in place: disk error"),
            "{put_back}"
        );
        assert!(!put_back.contains("recoverable folder"));
        done.cleanup = RecompressSourceCleanup::QuarantineFailed {
            detail: "disk error".into(),
            source_restored: false,
        };
        let not_put_back = result_lines(&done).join("\n");
        assert!(!not_put_back.contains("still in place"), "{not_put_back}");
        assert!(not_put_back.contains("Nothing was deleted"));
        assert!(not_put_back.contains(&recoverable.display().to_string()));
        assert!(not_put_back.contains("Undo here or in History"));
        assert!(not_put_back.contains("disk error"));
    }

    /// Both Gold Undo buttons (History and Organise) call this one function
    /// with a journal read back from disk, as after a restart.
    #[test]
    fn history_undo_routes_a_recompression_journal_through_the_core() {
        use archivefs_core::dat::rename_apply::journal::{journal_path, read_journal};
        for move_original in [false, true] {
            let fx = Fixture::new();
            let Some(tool) = fx.tool() else { return };
            let done = run(&fx.request(tool, move_original), &never(), &mut |_| {}).unwrap();
            let mut journal = read_journal(
                &journal_path(&done.journal_dir, &done.receipt.transaction_id).unwrap(),
            )
            .unwrap();
            let outcome = crate::optical_conversion_page::rollback_journal_transaction(
                &mut journal,
                &done.journal_dir,
                &never(),
            )
            .unwrap();
            assert_eq!(outcome.result, RollbackResult::FullyRolledBack);
            assert_eq!(std::fs::read(&fx.iso).unwrap(), fx.bytes);
            assert!(!fx.dir.path().join("games/Game.rvz").exists());
        }
    }

    #[test]
    fn history_undo_keeps_the_rvz_when_the_quarantined_original_cannot_return() {
        use archivefs_core::dat::rename_apply::journal::{journal_path, read_journal};
        let fx = Fixture::new();
        let Some(tool) = fx.tool() else { return };
        let done = run(&fx.request(tool, true), &never(), &mut |_| {}).unwrap();
        std::fs::write(&fx.iso, b"something else").unwrap();
        let rvz = std::fs::read(fx.dir.path().join("games/Game.rvz")).unwrap();
        let mut journal =
            read_journal(&journal_path(&done.journal_dir, &done.receipt.transaction_id).unwrap())
                .unwrap();
        let outcome = crate::optical_conversion_page::rollback_journal_transaction(
            &mut journal,
            &done.journal_dir,
            &never(),
        );
        assert!(!matches!(
            outcome.map(|outcome| outcome.result),
            Ok(RollbackResult::FullyRolledBack)
        ));
        assert_eq!(
            std::fs::read(fx.dir.path().join("games/Game.rvz")).unwrap(),
            rvz
        );
    }

    #[test]
    fn refusals_and_cancellation_say_why_and_change_nothing() {
        let fx = Fixture::new();
        let Some(tool) = fx.tool() else { return };
        // A file already at the RVZ path.
        std::fs::write(fx.dir.path().join("games/Game.rvz"), b"mine").unwrap();
        let error = run(&fx.request(tool.clone(), false), &never(), &mut |_| {}).unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        assert!(error.ends_with("The original was not changed."));
        std::fs::remove_file(fx.dir.path().join("games/Game.rvz")).unwrap();
        // Moving the original aside outside every source folder.
        let mut outside = fx.request(tool.clone(), true);
        outside.locations.as_mut().unwrap().roots = vec![fx.dir.path().join("elsewhere")];
        let error = run(&outside, &never(), &mut |_| {}).unwrap_err();
        assert!(
            error.contains("inside one of your source folders"),
            "{error}"
        );
        // Stopped before the start.
        let error = run(
            &fx.request(tool, false),
            &AtomicBool::new(true),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(error.starts_with("Stopped before anything was published"));
        assert_eq!(fx.games(), ["Game.iso"]);
        assert_eq!(std::fs::read(&fx.iso).unwrap(), fx.bytes);
    }
}
