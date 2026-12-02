//! Automatic background identification: one bounded pass is the ordinary
//! re-check and first-time matching, run without a button, yielding to other
//! work and never leaving part of a set behind.
use super::first_matching::inputs_for;
use super::*;
use crate::dat::auto_identify::{
    AutoPassHeld, AutoPassInputs, AutoPassLimits, AutoPassProgress, AutoPassReport, AutoPhase,
    run_background_pass,
};
use std::sync::Mutex;

fn limits(games_per_pass: usize, per_set: usize) -> AutoPassLimits {
    AutoPassLimits {
        games_per_pass,
        sets: ReauditLimits {
            max_games_per_set: per_set,
            max_bytes_per_set: u64::MAX,
        },
    }
}

fn pass_with(
    f: &Fixture,
    limits: AutoPassLimits,
    cancel: &AtomicBool,
    gate: &dyn Fn() -> Result<(), String>,
    busy: &(dyn Fn() -> bool + Sync),
    progress: &dyn Fn(AutoPassProgress),
) -> AutoPassReport {
    f.sized();
    let registry = f.registry();
    let inputs = inputs_for(&registry, f);
    let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
    run_background_pass(
        &f.db,
        &AutoPassInputs {
            configured: &configured,
            for_platform: &|platform| {
                crate::dat::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
            },
            resolve: &|id| {
                crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs)
            },
            trusted: &TrustedRoots::none(),
            gate,
            busy,
        },
        limits,
        cancel,
        progress,
    )
    .unwrap()
}

fn pass(f: &Fixture, limits: AutoPassLimits) -> AutoPassReport {
    pass_with(
        f,
        limits,
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| false,
        &|_| {},
    )
}

fn rows(f: &Fixture) -> BTreeMap<i64, Vec<(String, String)>> {
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let mut out: BTreeMap<i64, Vec<(String, String)>> = BTreeMap::new();
    let mut statement = conn
        .prepare("SELECT archive_id, dat_source_id, verification_state FROM library_dat_identities ORDER BY archive_id, dat_source_id")
        .unwrap();
    let found = statement
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?)))
        .unwrap();
    for row in found {
        let (id, source, state) = row.unwrap();
        out.entry(id).or_default().push((source, state));
    }
    out
}

/// Three #279 legacy rows (games 1-3), plus games never matched: 10 is in
/// the catalogue, 11 is not, 12 has no known system, 13 is a Game Boy game
/// that neither installed Game Boy catalogue lists.
fn world() -> Fixture {
    let f = Fixture::legacy_library(3);
    f.add(10, "new.tap", Some(&body(1)), Some("ZX Spectrum"));
    f.add(
        11,
        "unknown.tap",
        Some(b"in no catalogue"),
        Some("ZX Spectrum"),
    );
    f.add(12, "mystery.bin", Some(b"?"), None);
    f.add(13, "game.gb", Some(b"gb"), Some("Game Boy"));
    f
}

#[test]
fn a_pass_rechecks_legacy_rows_matches_new_games_and_promotes_nothing_uncertain() {
    let f = world();
    assert!(
        f.statuses().values().all(|s| *s == Status::MissingProof),
        "{:?}",
        f.statuses()
    );
    let phases = Mutex::new(Vec::new());
    let report = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| false,
        &|p| {
            if let AutoPassProgress::Phase { phase, games } = p {
                phases.lock().unwrap().push((phase, games));
            }
        },
    );
    assert_eq!(report.held, None);
    assert_eq!(
        *phases.lock().unwrap(),
        vec![(AutoPhase::Recheck, 3), (AutoPhase::FirstMatch, 3)]
    );
    assert_eq!(report.recheck.as_ref().unwrap().verified, 3);
    assert_eq!(report.first_match.as_ref().unwrap().verified, 1);
    assert!(!report.more_to_do());
    assert!(f.statuses().values().all(|s| *s == Status::Current));
    let rows = rows(&f);
    let verified = |id: i64| {
        rows.get(&id)
            .is_some_and(|r| r.iter().any(|(_, state)| state.starts_with("verified")))
    };
    assert!([1, 2, 3, 10].into_iter().all(verified), "{rows:#?}");
    // Not in the catalogue, no system, or listed by no Game Boy catalogue:
    // never verified.
    assert!(![11, 13].into_iter().any(verified), "{rows:#?}");
    assert!(!rows.contains_key(&12), "{rows:#?}");

    // Nothing left: the next pass reads nothing and writes nothing.
    let again = pass(&f, limits(100, 2));
    assert_eq!((again.read(), again.saved()), (0, 0), "{again:#?}");
    assert!(!again.more_to_do());
}

#[test]
fn the_pass_limit_leaves_the_rest_for_the_next_pass() {
    let f = world();
    let first = pass(&f, limits(2, 1));
    assert_eq!(first.read(), 2);
    assert!(first.left_for_later > 0 && first.more_to_do(), "{first:#?}");
    let mut passes = 1;
    while pass(&f, limits(2, 1)).more_to_do() {
        passes += 1;
        assert!(passes < 10, "the passes never finish");
    }
    assert!(f.statuses().values().all(|s| *s == Status::Current));
    let last = pass(&f, limits(2, 1));
    assert_eq!((last.read(), last.saved()), (0, 0));
}

#[test]
fn a_closed_writer_gate_or_other_library_work_reads_and_writes_nothing() {
    let f = world();
    let before = rows(&f);
    let gate = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Err("an older EmuWiz is running".into()),
        &|| false,
        &|_| {},
    );
    assert_eq!(
        gate.held,
        Some(AutoPassHeld::Gate("an older EmuWiz is running".into()))
    );
    let busy = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| true,
        &|_| {},
    );
    assert_eq!(busy.held, Some(AutoPassHeld::Busy));
    for report in [&gate, &busy] {
        assert!(report.recheck.is_none() && report.first_match.is_none());
        assert!(!report.more_to_do());
    }
    assert_eq!(rows(&f), before);
}

#[test]
fn other_work_starting_between_the_halves_holds_first_time_matching() {
    let f = world();
    // Other work begins once the last re-check set is saved.
    let busy = AtomicBool::new(false);
    let saved = std::sync::atomic::AtomicUsize::new(0);
    let report = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| busy.load(Ordering::Relaxed),
        &|p| {
            if let AutoPassProgress::Run(ReauditProgress::SetSaved { verified, .. }) = p
                && saved.fetch_add(verified, Ordering::Relaxed) + verified == 3
            {
                busy.store(true, Ordering::Relaxed);
            }
        },
    );
    assert_eq!(report.held, Some(AutoPassHeld::Busy));
    assert_eq!(report.recheck.as_ref().unwrap().verified, 3);
    assert!(report.first_match.is_none());
    assert!(!rows(&f).contains_key(&10));
}

#[test]
fn a_stop_during_a_set_keeps_finished_sets_and_leaves_no_part_of_that_set() {
    let f = Fixture::legacy_library(6);
    let legacy: BTreeMap<i64, serde_json::Value> = (1..=6).map(|id| (id, f.facts(id))).collect();
    let cancel = AtomicBool::new(false);
    let sets = std::cell::Cell::new(0);
    let report = pass_with(&f, limits(100, 2), &cancel, &|| Ok(()), &|| false, &|p| {
        match p {
            AutoPassProgress::Run(ReauditProgress::SetStarted { .. }) => {
                sets.set(sets.get() + 1);
            }
            // Stop while the second set is being read.
            AutoPassProgress::Run(ReauditProgress::Audit(_)) if sets.get() == 2 => {
                cancel.store(true, Ordering::Relaxed);
            }
            _ => {}
        }
    });
    assert_eq!(report.held, Some(AutoPassHeld::Cancelled));
    assert!(!report.more_to_do());
    let run = report.recheck.as_ref().unwrap();
    assert_eq!((run.sets_saved, run.verified), (1, 2), "{run:#?}");
    let statuses = f.statuses();
    let current: Vec<i64> = statuses
        .iter()
        .filter(|(_, s)| **s == Status::Current)
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(current.len(), 2, "{statuses:?}");
    // Every other row is exactly the legacy row it was: nothing half saved.
    for (id, facts) in &legacy {
        if !current.contains(id) {
            assert_eq!(&f.facts(*id), facts, "game {id}");
            assert_eq!(statuses[id], Status::MissingProof);
        }
    }
    // The next pass finishes the rest.
    let rest = pass(&f, limits(100, 2));
    assert_eq!(rest.recheck.as_ref().unwrap().verified, 4);
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}

#[test]
fn a_check_someone_asks_for_waits_for_the_background_pass_to_yield_instead_of_failing() {
    let f = Fixture::legacy_library(12);
    let (started, set_started) = std::sync::mpsc::channel();
    let report = std::thread::scope(|scope| {
        let background = scope.spawn(|| {
            pass_with(
                &f,
                limits(100, 1),
                &AtomicBool::new(false),
                &|| Ok(()),
                &|| false,
                &|p| {
                    if let AutoPassProgress::Run(ReauditProgress::SetSaved { .. }) = p {
                        let _ = started.send(());
                        // Slow enough that the pass is still running below.
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                },
            )
        });
        set_started.recv().unwrap();
        // The person's own re-check of everything left: not refused.
        let foreground = f.reaudit(4);
        assert!(foreground.stopped.is_none(), "{foreground:#?}");
        (background.join().unwrap(), foreground)
    });
    let (background, foreground) = report;
    assert_eq!(background.held, Some(AutoPassHeld::Busy), "{background:#?}");
    let by_background = background.recheck.as_ref().unwrap().verified;
    assert!(by_background >= 1 && by_background < 12);
    // The person's plan was made while the pass ran, so it may hold a game
    // the pass finished meanwhile; that one is simply read again.
    assert!(by_background + foreground.verified >= 12);
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}
