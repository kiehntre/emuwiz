//! What Play shows a Flatpak RetroArch because of where its own settings keep
//! saves, for the launch command preview.
//!
//! When RetroArch is set to keep saves beside the game, Play shows the game's
//! folder read-write (`archivefs_core::launch::execution::flatpak_play_save_grants`).
//! Finding that out reads RetroArch's settings files, the mount table and the
//! game's folder, which may be on slow storage, so it is done here on a worker
//! thread for the focused game and handed to the preview, which runs every
//! frame. Until the answer is known the preview says so instead of showing a
//! command that may not be the one Play runs.
use archivefs_core::{emulator_environment::retroarch::RetroArchProfile, launch};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

/// What Play adds for one core, or why Play refuses.
pub(crate) type Grants = Result<Vec<launch::installation::VisibilityGrant>, String>;

/// The focused game and the Flatpak RetroArch cores that may start it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub path: PathBuf,
    pub platform_id: String,
    pub core_stems: Vec<String>,
    /// The Flatpak profile's settings file, so a different profile is a
    /// different selection.
    pub settings: String,
}

/// The answer for the current selection, per core; `None` while not known.
#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot(Option<BTreeMap<String, Grants>>);

impl Snapshot {
    pub(crate) fn known(answers: BTreeMap<String, Grants>) -> Self {
        Self(Some(answers))
    }
    /// What Play adds for `core_stem`: `None` while it is not known yet.
    pub(crate) fn for_core(&self, core_stem: &str) -> Option<&Grants> {
        self.0.as_ref().and_then(|answers| answers.get(core_stem))
    }
}

fn gather(selection: &Selection, profile: &RetroArchProfile) -> Snapshot {
    Snapshot::known(
        selection
            .core_stems
            .iter()
            .map(|core| {
                (
                    core.clone(),
                    launch::execution::flatpak_play_save_grants(
                        profile,
                        core,
                        &selection.platform_id,
                        &selection.path,
                    ),
                )
            })
            .collect(),
    )
}

#[derive(Default)]
pub(crate) struct Controller {
    selection: Option<Selection>,
    pending: Option<(Selection, Receiver<Snapshot>)>,
    current: Snapshot,
    checked: Option<Instant>,
    repaint: Option<eframe::egui::Context>,
}

impl Controller {
    pub(crate) fn set_repaint_context(&mut self, context: &eframe::egui::Context) {
        self.repaint = Some(context.clone());
    }

    /// The current answer for `selection`, starting (or refreshing, every
    /// few seconds, so a settings change is seen) the worker as needed.
    /// Never reads anything on the calling thread.
    pub(crate) fn snapshot(
        state: &Arc<Mutex<Self>>,
        selection: Selection,
        profile: &RetroArchProfile,
    ) -> Snapshot {
        let Ok(mut state) = state.lock() else {
            return Snapshot::default();
        };
        if state.selection.as_ref() != Some(&selection) {
            state.selection = Some(selection.clone());
            state.current = Snapshot::default();
            state.checked = None;
        }
        if let Some((job, receiver)) = state.pending.take() {
            match receiver.try_recv() {
                Ok(snapshot) if job == selection => {
                    state.current = snapshot;
                    state.checked = Some(Instant::now());
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => state.pending = Some((job, receiver)),
                Err(TryRecvError::Disconnected) => {
                    state.checked = Some(Instant::now());
                }
            }
        }
        if state.pending.is_none()
            && state
                .checked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            let (tx, rx) = mpsc::channel();
            state.pending = Some((selection.clone(), rx));
            let repaint = state.repaint.clone();
            let profile = profile.clone();
            std::thread::spawn(move || {
                let _ = tx.send(gather(&selection, &profile));
                if let Some(context) = repaint {
                    context.request_repaint();
                }
            });
        }
        if let Some(context) = &state.repaint {
            context.request_repaint_after(Duration::from_secs(5));
        }
        state.current.clone()
    }
}
