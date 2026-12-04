//! Whether the selected game's storage is delivering its file right now.
//!
//! A remote-backed file can still be listed after its data has gone, and a
//! read of it then hangs for half a minute. The answer comes from
//! [`archivefs_core::source_availability`], whose reader is a child process
//! stopped at a deadline, and is asked for on a worker thread: this thread
//! only reads the mount table (once per selected game) and never the file.
//!
//! A file on this computer's own disks is never probed. For anything else
//! the card says Checking until the answer is in, Play is only started on an
//! answer taken at the press (see [`SourceCheck::fresh_for_play`]), and an
//! answer is never refreshed in the background: one small read per look,
//! one per Play, one per Recheck.

use super::{GameReadinessSummary, ReadinessAction, ReadinessPresentationState, SourceSummary};
use archivefs_core::save_library::storage::Storage;
use archivefs_core::source_availability::{Availability, ProbeResult};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// A Play press accepts an answer this much older than itself.
const FRESH_FOR_PLAY: Duration = Duration::from_secs(10);

pub(crate) type Prober = Arc<dyn Fn(&Path) -> ProbeResult + Send + Sync>;
type Classifier = fn(&Path) -> Storage;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Answer {
    Pending,
    Known(ProbeResult),
}

/// The selected game's availability answer, asked for by at most one worker
/// per path.
pub(crate) struct SourceCheck {
    path: Option<PathBuf>,
    storage: Storage,
    generation: u64,
    /// The answer and when it arrived.
    result: Option<(ProbeResult, Instant)>,
    /// The generation a worker is out for.
    in_flight: Option<u64>,
    classify: Classifier,
    prober: Option<Prober>,
    tx: Sender<(u64, ProbeResult)>,
    rx: Receiver<(u64, ProbeResult)>,
}

impl Default for SourceCheck {
    /// The real probe. In unit tests nothing is probed unless a test asks
    /// (see [`SourceCheck::with_prober`]): every file reads as local.
    fn default() -> Self {
        #[cfg(not(test))]
        let check = {
            let prober = archivefs_core::source_availability::SourceProber::live().ok();
            Self::new(
                |path| {
                    archivefs_core::save_library::storage::Mounts::live()
                        .place(path)
                        .storage
                },
                prober.map(|prober| Arc::new(move |path: &Path| prober.probe(path)) as Prober),
            )
        };
        #[cfg(test)]
        let check = Self::new(|_| Storage::Local, None);
        check
    }
}

impl SourceCheck {
    fn new(classify: Classifier, prober: Option<Prober>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            path: None,
            storage: Storage::Local,
            generation: 0,
            result: None,
            in_flight: None,
            classify,
            prober,
            tx,
            rx,
        }
    }

    /// Every file is treated as remote-backed and answered by `prober`.
    #[cfg(test)]
    pub(crate) fn with_prober(prober: Prober) -> Self {
        Self::new(|_| Storage::Remote, Some(prober))
    }

    fn drain(&mut self) {
        while let Ok((generation, result)) = self.rx.try_recv() {
            if self.in_flight == Some(generation) {
                self.in_flight = None;
            }
            if generation == self.generation {
                self.result = Some((result, Instant::now()));
            }
        }
    }

    /// Move to `path`, forgetting another file's answer. Reads the mount
    /// table once; nothing of the file.
    fn track(&mut self, path: &Path) {
        if self.path.as_deref() != Some(path) {
            self.generation += 1;
            self.result = None;
            self.storage = (self.classify)(path);
            self.path = Some(path.to_path_buf());
        }
    }

    /// Local storage, or no probe to ask: answered without one.
    fn unprobed(&self) -> Option<ProbeResult> {
        (self.storage == Storage::Local || self.prober.is_none()).then(|| ProbeResult {
            availability: Availability::Available,
            storage: self.storage,
            elapsed: Duration::ZERO,
            bytes_read: 0,
            reader_ended: true,
            detail: "Not probed.".into(),
        })
    }

    fn start(&mut self, repaint: &egui::Context) {
        let (Some(path), Some(prober)) = (self.path.clone(), self.prober.clone()) else {
            return;
        };
        if self.in_flight == Some(self.generation) {
            return;
        }
        let (generation, tx, repaint) = (self.generation, self.tx.clone(), repaint.clone());
        let spawned = std::thread::Builder::new()
            .name("source-availability".into())
            .spawn(move || {
                let result = prober(&path);
                let _ = tx.send((generation, result));
                repaint.request_repaint();
            });
        if spawned.is_ok() {
            self.in_flight = Some(self.generation);
        }
    }

    /// Per-frame entry: the answer for `path`, asked for once when `repaint`
    /// is given. Never blocks and never touches the file on this thread.
    pub(crate) fn poll(&mut self, path: &Path, repaint: Option<&egui::Context>) -> Answer {
        self.drain();
        self.track(path);
        if let Some(local) = self.unprobed() {
            return Answer::Known(local);
        }
        match (&self.result, repaint) {
            (Some((result, _)), _) => Answer::Known(result.clone()),
            (None, Some(repaint)) => {
                self.start(repaint);
                Answer::Pending
            }
            (None, None) => Answer::Pending,
        }
    }

    /// The answer a Play pressed at `asked` may start on: one taken no
    /// earlier than shortly before the press. An older one is asked again,
    /// and the card says Checking meanwhile.
    pub(crate) fn fresh_for_play(
        &mut self,
        path: &Path,
        asked: Instant,
        repaint: &egui::Context,
    ) -> Answer {
        self.drain();
        self.track(path);
        if let Some(local) = self.unprobed() {
            return Answer::Known(local);
        }
        if let Some((result, at)) = &self.result
            && *at + FRESH_FOR_PLAY >= asked
        {
            return Answer::Known(result.clone());
        }
        self.result = None;
        self.start(repaint);
        Answer::Pending
    }

    /// Recheck: the next look asks the storage again.
    pub(crate) fn forget(&mut self) {
        self.generation += 1;
        self.result = None;
    }
}

/// The answer on the card. A source that is not delivering is never offered
/// for Play and never left reading as Checking; a more specific refusal
/// (no emulator, missing BIOS) keeps its own wording.
pub(crate) fn apply(summary: &mut GameReadinessSummary, result: &ProbeResult) {
    if result.availability == Availability::Slow
        && summary.primary_action == Some(ReadinessAction::Play)
    {
        summary
            .warnings
            .push("This game's storage is answering slowly. Starting it may take a while.".into());
    }
    if result.availability.playable()
        || !(summary.primary_action == Some(ReadinessAction::Play)
            || summary.status == ReadinessPresentationState::Checking)
    {
        return;
    }
    summary.status = ReadinessPresentationState::SourceUnavailable;
    summary.headline = "Not available right now".into();
    summary.explanation = match result.availability {
        Availability::AgedOut => "This game's storage still lists the file but is not delivering it. Remote files can expire and then have to be fetched again by the service that provides them. EmuWiz stopped waiting after a few seconds and changed nothing. Recheck readiness to try again.",
        _ => "This game's storage did not answer, or the file is not there right now. Check that the storage is connected, then Recheck readiness to try again. Nothing was changed.",
    }
    .into();
    summary.source = SourceSummary::Unavailable;
    summary.primary_action = Some(ReadinessAction::RecheckReadiness);
    summary.warnings.clear();
    summary.details.push(result.detail.clone());
}

/// No answer yet: Play is not offered until the storage has answered.
pub(crate) fn apply_pending(summary: &mut GameReadinessSummary) {
    if !matches!(
        summary.status,
        ReadinessPresentationState::Ready | ReadinessPresentationState::ReadyWithWarnings
    ) || summary.primary_action != Some(ReadinessAction::Play)
    {
        return;
    }
    summary.status = ReadinessPresentationState::Checking;
    summary.headline = "Checking the game's storage".into();
    summary.explanation =
        "EmuWiz is checking that this game's storage is delivering the file. This takes a few seconds at most and reads only its first few kilobytes."
            .into();
    summary.primary_action = None;
    summary.warnings.clear();
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Not a test normally; the probe's reader when a test starts it.
    #[test]
    fn helper_entry() {
        if std::env::var_os("EMUWIZ_SOURCE_PROBE_CHILD").is_some() {
            let mut arguments: Vec<_> = std::env::args_os().collect();
            archivefs_core::source_availability::run_helper(
                &arguments.split_off(arguments.len() - 1),
            )
            .unwrap();
        }
    }

    /// The real probe and its real reader (this test program run again),
    /// with a short deadline.
    pub(crate) fn real_prober(deadline: Duration) -> Prober {
        let mut prober = archivefs_core::source_availability::SourceProber::new(
            std::env::current_exe().unwrap(),
            [
                "--exact",
                "gui_v2::launch_readiness_summary::source_availability::tests::helper_entry",
                "--nocapture",
                "--test-threads=1",
            ]
            .map(Into::into)
            .to_vec(),
        );
        prober
            .environment
            .push(("EMUWIZ_SOURCE_PROBE_CHILD".into(), "1".into()));
        prober.deadline = deadline;
        Arc::new(move |path: &Path| prober.probe_as(path, Storage::Remote))
    }

    fn result(availability: Availability) -> ProbeResult {
        ProbeResult {
            availability,
            storage: Storage::Remote,
            elapsed: Duration::from_millis(5),
            bytes_read: 0,
            reader_ended: true,
            detail: "seen".into(),
        }
    }

    fn counted(availability: Availability) -> (Prober, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        (
            Arc::new(move |_: &Path| {
                seen.fetch_add(1, Ordering::SeqCst);
                result(availability)
            }),
            count,
        )
    }

    fn settle(check: &mut SourceCheck, path: &Path) -> Answer {
        let context = egui::Context::default();
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            match check.poll(path, Some(&context)) {
                Answer::Pending if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                answer => return answer,
            }
        }
    }

    fn ready() -> GameReadinessSummary {
        let mut summary = super::super::not_started_summary();
        summary.status = ReadinessPresentationState::Ready;
        summary.primary_action = Some(ReadinessAction::Play);
        summary
    }

    #[test]
    fn a_local_file_is_answered_without_a_probe() {
        let (prober, count) = counted(Availability::AgedOut);
        let mut check = SourceCheck::new(|_| Storage::Local, Some(prober));
        let context = egui::Context::default();
        let answer = check.poll(Path::new("/games/a.bin"), Some(&context));
        assert!(matches!(answer, Answer::Known(r) if r.availability.playable()));
        let answer = check.fresh_for_play(Path::new("/games/a.bin"), Instant::now(), &context);
        assert!(matches!(answer, Answer::Known(r) if r.availability.playable()));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn one_probe_per_look_and_no_refresh_behind_the_persons_back() {
        let (prober, count) = counted(Availability::Available);
        let mut check = SourceCheck::with_prober(prober);
        let path = Path::new("/remote/a.zip");
        // Without a context to wake, nothing is asked.
        assert_eq!(check.poll(path, None), Answer::Pending);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert_eq!(
            settle(&mut check, path),
            Answer::Known(result(Availability::Available))
        );
        for _ in 0..50 {
            assert!(matches!(settle(&mut check, path), Answer::Known(_)));
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // Another game: its own answer, never the first one's.
        let other = Path::new("/remote/b.zip");
        let context = egui::Context::default();
        assert_eq!(check.poll(other, Some(&context)), Answer::Pending);
        settle(&mut check, other);
        assert_eq!(count.load(Ordering::SeqCst), 2);
        // Recheck asks again.
        check.forget();
        assert_eq!(check.poll(other, Some(&context)), Answer::Pending);
        settle(&mut check, other);
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn play_takes_an_answer_from_the_press_not_an_old_one() {
        let (prober, count) = counted(Availability::Available);
        let mut check = SourceCheck::with_prober(prober);
        let path = Path::new("/remote/a.zip");
        let context = egui::Context::default();
        settle(&mut check, path);
        // Pressed just now: the answer from the look is fresh enough.
        assert!(matches!(
            check.fresh_for_play(path, Instant::now(), &context),
            Answer::Known(_)
        ));
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // Pressed long after the look: asked again, Checking meanwhile.
        let later = Instant::now() + FRESH_FOR_PLAY + Duration::from_secs(1);
        assert_eq!(check.fresh_for_play(path, later, &context), Answer::Pending);
        assert_eq!(check.poll(path, None), Answer::Pending);
        let until = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_card_says_not_available_with_a_retry_and_never_offers_play() {
        for (availability, word) in [
            (Availability::AgedOut, "still lists the file"),
            (Availability::Unavailable, "did not answer"),
        ] {
            let mut summary = ready();
            summary.warnings.push("old".into());
            apply(&mut summary, &result(availability));
            assert_eq!(
                summary.status,
                ReadinessPresentationState::SourceUnavailable
            );
            assert_eq!(summary.headline, "Not available right now");
            assert!(
                summary.explanation.contains(word),
                "{}",
                summary.explanation
            );
            assert_eq!(
                summary.primary_action,
                Some(ReadinessAction::RecheckReadiness)
            );
            assert_eq!(summary.source, SourceSummary::Unavailable);
            assert!(summary.warnings.is_empty());
            assert!(!super::super::compact(&summary, false).play_enabled);
        }
        // Still reading as Checking is replaced too.
        let mut checking = super::super::not_started_summary();
        apply(&mut checking, &result(Availability::AgedOut));
        assert_eq!(checking.headline, "Not available right now");
        // A more specific refusal keeps its own wording.
        let mut emulator = ready();
        emulator.status = ReadinessPresentationState::NeedsEmulator;
        emulator.primary_action = Some(ReadinessAction::SetUpEmulator);
        let before = emulator.clone();
        apply(&mut emulator, &result(Availability::AgedOut));
        assert_eq!(emulator, before);
    }

    #[test]
    fn available_keeps_play_slow_says_so_and_pending_holds_play_back() {
        let mut summary = ready();
        apply(&mut summary, &result(Availability::Available));
        assert_eq!(summary, ready());
        apply(&mut summary, &result(Availability::Slow));
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
        assert!(summary.warnings[0].contains("slowly"));

        let mut pending = ready();
        apply_pending(&mut pending);
        assert_eq!(pending.status, ReadinessPresentationState::Checking);
        assert_eq!(pending.primary_action, None);
        assert!(!super::super::compact(&pending, false).play_enabled);
        let mut refused = ready();
        refused.status = ReadinessPresentationState::NeedsFirmware;
        refused.primary_action = Some(ReadinessAction::CheckFirmware);
        let before = refused.clone();
        apply_pending(&mut refused);
        assert_eq!(refused, before);
    }
}
