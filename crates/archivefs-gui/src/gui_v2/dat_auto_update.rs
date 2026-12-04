//! Automatic DAT catalogue updates: once per session, shortly after the
//! library first loads, every managed source set to update automatically
//! that is due is checked, and updated when a newer revision exists, through
//! the same verified download as the person's own Update (the previous
//! snapshot is kept for rollback). Manual, disabled and local-import sources
//! are never touched. A changed catalogue reloads the library, so automatic
//! identification checks again against it (and takes its verified library
//! backup first, as always).
use archivefs_core::dat::updates::{ManagedDatSourceId, ManagedDatUpdateOutcome};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[cfg(test)]
#[path = "dat_auto_update_tests.rs"]
mod tests;

type Outcomes = Result<Vec<(ManagedDatSourceId, ManagedDatUpdateOutcome)>, String>;

#[derive(Default)]
pub(super) struct State {
    started: bool,
    job: Option<u64>,
    receiver: Option<Receiver<Outcomes>>,
}

/// What a finished run says in Activity: (summary, technical detail,
/// whether a catalogue changed).
pub(super) fn summary(outcomes: &Outcomes) -> (String, Option<String>, bool) {
    let outcomes = match outcomes {
        Ok(outcomes) => outcomes,
        Err(error) => {
            return (
                "DAT catalogues could not be checked for updates.".into(),
                Some(error.clone()),
                false,
            );
        }
    };
    let (mut updated, mut current, mut problems) = (0usize, 0usize, Vec::new());
    for (source, outcome) in outcomes {
        match outcome {
            ManagedDatUpdateOutcome::Updated { .. } => updated += 1,
            ManagedDatUpdateOutcome::UpToDate { .. } | ManagedDatUpdateOutcome::Disabled => {
                current += 1
            }
            ManagedDatUpdateOutcome::UpdateAvailable { .. } => problems.push(format!(
                "{source}: a newer revision was found but not installed"
            )),
            ManagedDatUpdateOutcome::Offline => problems.push(format!("{source}: offline")),
            ManagedDatUpdateOutcome::RateLimited { .. } => problems.push(format!(
                "{source}: the provider asked to wait; tried again later"
            )),
            ManagedDatUpdateOutcome::Failed { detail, .. } => {
                problems.push(format!("{source}: {detail}"))
            }
        }
    }
    let mut text = if outcomes.is_empty() {
        "No DAT catalogue was due an update.".to_string()
    } else {
        format!("{updated} DAT catalogues updated, {current} already up to date.")
    };
    if !problems.is_empty() {
        text.push_str(&format!(
            " {} could not be updated now; Check and Update stay available on the DAT page.",
            problems.len()
        ));
    }
    let technical = (!problems.is_empty()).then(|| problems.join("\n"));
    (text, technical, updated > 0)
}

/// The real run: the person's managed sources and catalogue store, over
/// HTTPS, at low priority.
fn production_run() -> Outcomes {
    use archivefs_core::dat::updates::{
        HttpsManagedDatTransport, ManagedDatUpdateOptions, managed_dat_root,
        run_due_automatic_updates,
    };
    archivefs_core::dat::auto_identify::lower_this_thread_priority();
    let sources = archivefs_core::dat::managed_sources::load_managed_dat_sources_default()
        .map_err(|e| e.to_string())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let options = ManagedDatUpdateOptions::new(managed_dat_root().map_err(|e| e.to_string())?, now);
    run_due_automatic_updates(&sources, &options, &HttpsManagedDatTransport::default())
        .map_err(|e| e.to_string())
}

impl super::App {
    /// Called every frame: starts the session's one run once the library and
    /// preferences are ready, and reports it when it ends.
    pub(super) fn poll_dat_auto_update(&mut self) -> bool {
        if !self.dat_auto_update.started && self.loaded && self.preferences_restored {
            self.dat_auto_update.started = true;
            // Tests never reach the network or the person's catalogues.
            if !cfg!(test) {
                self.start_dat_auto_update(production_run);
            }
        }
        let Some(receiver) = &self.dat_auto_update.receiver else {
            return false;
        };
        let outcomes = match receiver.try_recv() {
            Ok(outcomes) => outcomes,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("the update worker stopped unexpectedly".into()),
        };
        self.dat_auto_update.receiver = None;
        let (text, technical, changed) = summary(&outcomes);
        if let Some(job) = self.dat_auto_update.job.take() {
            if technical.is_some() && !changed {
                self.activity.finish_minor(
                    job,
                    "DAT catalogue updates",
                    text,
                    technical.unwrap_or_default(),
                );
            } else {
                self.activity.finish(job, text, None);
            }
        }
        changed
    }

    pub(super) fn start_dat_auto_update(
        &mut self,
        run: impl FnOnce() -> Outcomes + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let job = self.activity.queue(
            "Checking DAT catalogues for updates",
            super::routes::Route::Section(super::routes::Section::Setup),
            false,
        );
        self.activity.start(job);
        self.dat_auto_update.job = Some(job);
        self.dat_auto_update.receiver = Some(receiver);
        super::backend::spawn_worker(move || {
            let _ = sender.send(run());
        });
    }
}
