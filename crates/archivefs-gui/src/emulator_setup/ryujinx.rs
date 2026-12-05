//! Nintendo Switch readiness for Ryujinx: one game file, one installation.
//! Only names and file facts are looked at, on a worker thread; the launch
//! repeats every check. EmuWiz never opens the keys, the firmware or the game.
use archivefs_core::launch::{
    self, CanonicalIdentityStatus, LaunchContentRef, LaunchPlan, ryujinx,
};
use eframe::egui;

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

const CHECKING: &str = "Checking this Nintendo Switch game…";
const NOT_IDENTIFIED: &str = "Game not identified: a Switch game file can only be read with the console's keys, which EmuWiz never touches. Ryujinx identifies the game itself when it starts.";
const VERIFIED: &str = "Verified by a catalogue: this file is an exact match for a Nintendo Switch game. EmuWiz does not look inside it, so the match identifies the file; it does not promise the game starts.";

#[derive(Clone, Default)]
enum State {
    #[default]
    Checking,
    Ready(ryujinx::Offer),
    Refused(ryujinx::Refusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Blocked {
    No,
    Checking,
    NotInstalled,
    KeysMissing,
    Game,
}

#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    path: Option<PathBuf>,
    state: State,
    /// A current catalogue match for exactly this file, from the library.
    verified: bool,
}

impl Snapshot {
    fn pending(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            ..Default::default()
        }
    }

    pub(crate) fn launch_request(&self) -> Option<crate::launch_readiness_page::ryujinx::Request> {
        match &self.state {
            State::Ready(offer) => Some(crate::launch_readiness_page::ryujinx::Request::play(
                offer.clone(),
                self.verified,
            )),
            _ => None,
        }
    }

    /// Ryujinx is installed but has no keys: it can be opened so the person
    /// installs them there.
    pub(crate) fn setup_request(&self) -> Option<crate::launch_readiness_page::ryujinx::Request> {
        match &self.state {
            State::Refused(ryujinx::Refusal::KeysMissing(_)) => Some(
                crate::launch_readiness_page::ryujinx::Request::setup(self.path.clone()?),
            ),
            _ => None,
        }
    }

    /// Why Play is not offered, for choosing the heading and next step.
    pub(crate) fn blocked(&self) -> Blocked {
        match &self.state {
            State::Checking => Blocked::Checking,
            State::Ready(_) => Blocked::No,
            State::Refused(ryujinx::Refusal::NotInstalled(_)) => Blocked::NotInstalled,
            State::Refused(ryujinx::Refusal::KeysMissing(_)) => Blocked::KeysMissing,
            State::Refused(ryujinx::Refusal::Game(_)) => Blocked::Game,
        }
    }

    pub(crate) fn is_verified(&self) -> bool {
        self.verified
    }

    /// Still checking: neither ready nor refused.
    pub(crate) fn is_checking(&self) -> bool {
        matches!(self.state, State::Checking)
    }

    fn installed(&self) -> bool {
        matches!(
            self.state,
            State::Ready(_) | State::Refused(ryujinx::Refusal::KeysMissing(_))
        )
    }

    pub(crate) fn identity_warning(&self) -> &'static str {
        if self.verified {
            VERIFIED
        } else {
            NOT_IDENTIFIED
        }
    }

    pub(crate) fn reason(&self) -> String {
        match &self.state {
            State::Checking => CHECKING.into(),
            State::Refused(refusal) => refusal.explanation(),
            State::Ready(offer) => format!(
                "Ready: Ryujinx ({}) starts this game from where it is. Your game file is never written or copied.",
                offer.installation.kind_label()
            ),
        }
    }

    pub(crate) fn plan(&self) -> LaunchPlan {
        let identity = match &self.path {
            Some(path) => CanonicalIdentityStatus::Resolved(launch::ResolvedIdentity {
                platform_id: ryujinx::PLATFORM_ID.into(),
                game_key: format!(
                    "switch-file:{}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
            }),
            None => CanonicalIdentityStatus::Unknown,
        };
        let content = LaunchContentRef {
            kind: Some(launch::LaunchContentKind::Unknown),
            container: Some(launch::LaunchContainerKind::PlainFile),
            resolved_path: self.path.clone(),
            requires_mount: false,
            provenance: "Nintendo Switch game file; its content is not read".into(),
        };
        let inputs: Vec<_> = self
            .installed()
            .then(|| launch::StandaloneProfileInput {
                adapter_id: ryujinx::ADAPTER_ID,
                profile_id: ryujinx::ADAPTER_ID.into(),
                profile_path: None,
                eligible: true,
                firmware: launch::FirmwareReadiness::PresentUnverified,
            })
            .into_iter()
            .collect();
        let env = archivefs_core::emulator_environment::retroarch::RetroArchEnvironmentReport {
            format_version: 2,
            profiles: vec![],
            diagnostics: vec![],
        };
        let mut plan = launch::build_launch_plan(&identity, &content, &inputs, &env, &[]);
        let ready = self.launch_request().is_some();
        for candidate in &mut plan.candidates {
            if ready {
                candidate.warnings.push(launch::LaunchWarning::new(
                    launch::LaunchWarningKind::IdentityUnverified,
                    self.identity_warning(),
                ));
                if candidate.readiness == launch::LaunchReadiness::Ready {
                    candidate.readiness = launch::LaunchReadiness::ReadyWithWarnings;
                }
            } else {
                candidate.blockers.insert(
                    0,
                    launch::LaunchBlocker::new(
                        launch::LaunchBlockerKind::CandidateBlocked,
                        self.reason(),
                    ),
                );
                candidate.readiness = launch::LaunchReadiness::Blocked;
            }
        }
        let count = |wanted| {
            plan.candidates
                .iter()
                .filter(|c| c.readiness == wanted)
                .count()
        };
        plan.summary = launch::LaunchPlanSummary {
            candidates: plan.candidates.len(),
            ready: count(launch::LaunchReadiness::Ready),
            ready_with_warnings: count(launch::LaunchReadiness::ReadyWithWarnings),
            blocked: count(launch::LaunchReadiness::Blocked),
        };
        plan
    }

    pub(crate) fn details(&self) -> Vec<String> {
        let mut details = Vec::new();
        if let State::Ready(offer) = &self.state {
            if offer.game.content.linked() {
                details.push(format!(
                    "Linked game: Ryujinx is given the real file, {}.",
                    offer.game.content.real.display()
                ));
            }
            details.push(
                "Saves and settings stay in Ryujinx's own profile, never beside the game.".into(),
            );
            details.push(
                "If Ryujinx asks for firmware, choose Actions → Install Firmware there.".into(),
            );
        }
        details
    }

    pub(crate) fn show(&self, ui: &mut egui::Ui) {
        crate::ui::components::card(ui, |ui| {
            ui.strong("Nintendo Switch / Ryujinx");
            ui.label(self.reason());
            if self.launch_request().is_some() {
                ui.label(self.identity_warning());
            }
            for detail in self.details() {
                ui.label(detail);
            }
        });
    }
}

/// Whether this library row is a Switch game Ryujinx could be asked to start:
/// a `.xci`/`.nsp` file whose system is Switch by the catalogue or by the
/// saved identity report. The file name alone (in another system's folder) is
/// not enough.
pub(crate) fn applies(
    path: &std::path::Path,
    catalogue_platform: Option<&str>,
    report_is_switch: bool,
) -> bool {
    ryujinx::is_game_path(path)
        && (report_is_switch
            || catalogue_platform
                .and_then(archivefs_core::canonical_platform_for_alias)
                .is_some_and(|platform| platform == ryujinx::PLATFORM_ID))
}

fn gather(path: &std::path::Path) -> State {
    let Some(roots) = ryujinx::Roots::from_environment() else {
        return State::Refused(ryujinx::Refusal::NotInstalled(
            "The home folder is unknown, so Ryujinx cannot be looked for.".into(),
        ));
    };
    match ryujinx::offer(path, &roots) {
        Ok(offer) => State::Ready(offer),
        Err(refusal) => State::Refused(refusal),
    }
}

#[derive(Default)]
pub(crate) struct Controller {
    path: Option<PathBuf>,
    pending: Option<(PathBuf, Receiver<State>)>,
    current: Snapshot,
    checked: Option<Instant>,
    repaint: Option<egui::Context>,
}

impl Controller {
    pub(crate) fn set_repaint_context(&mut self, ctx: &egui::Context) {
        self.repaint = Some(ctx.clone());
    }

    pub(crate) fn snapshot(state: &Arc<Mutex<Self>>, path: PathBuf, verified: bool) -> Snapshot {
        let Ok(mut state) = state.lock() else {
            return Snapshot {
                path: Some(path),
                state: State::Refused(ryujinx::Refusal::NotInstalled(
                    "The Nintendo Switch check is unavailable; restart EmuWiz.".into(),
                )),
                verified,
            };
        };
        if state.path.as_ref() != Some(&path) {
            state.path = Some(path.clone());
            state.current = Snapshot::pending(path.clone());
            state.checked = None;
        }
        if let Some((job, rx)) = state.pending.take() {
            match rx.try_recv() {
                Ok(value) if job == path => {
                    state.current.state = value;
                    state.checked = Some(Instant::now());
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => state.pending = Some((job, rx)),
                Err(TryRecvError::Disconnected) => {
                    state.current.state = State::Refused(ryujinx::Refusal::Game(
                        "The Nintendo Switch check stopped; re-check this game.".into(),
                    ));
                    state.checked = Some(Instant::now());
                }
            }
        }
        if state.pending.is_none()
            && state
                .checked
                .is_none_or(|at| at.elapsed() > Duration::from_secs(5))
        {
            let (tx, rx) = mpsc::channel();
            state.pending = Some((path.clone(), rx));
            let repaint = state.repaint.clone();
            std::thread::spawn(move || {
                let _ = tx.send(gather(&path));
                if let Some(ctx) = repaint {
                    crate::emulator_setup::answers::arrived(&ctx);
                    ctx.request_repaint();
                }
            });
        }
        Snapshot {
            verified,
            ..state.current.clone()
        }
    }
}

#[cfg(test)]
impl Snapshot {
    /// A snapshot with a known answer, for tests of what the page shows.
    pub(crate) fn for_test(
        path: PathBuf,
        answer: Result<ryujinx::Offer, ryujinx::Refusal>,
        verified: bool,
    ) -> Self {
        Self {
            path: Some(path),
            state: match answer {
                Ok(offer) => State::Ready(offer),
                Err(refusal) => State::Refused(refusal),
            },
            verified,
        }
    }
}

#[cfg(test)]
mod tests;
