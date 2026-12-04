//! Play history over the session journal. Every folder is a temporary one.

use super::super::ContinuityError;
use super::super::session::{
    SessionEnd, SessionGame, SessionJournal, SessionLaunch, SessionRecord, SessionState,
};
use super::*;
use std::fs;
use std::path::Path;

fn game(id: i64, title: &str) -> SessionGame {
    SessionGame {
        library_id: Some(id),
        title: title.into(),
        product_code: None,
        content_path: None,
    }
}

fn retroarch() -> SessionLaunch {
    SessionLaunch {
        emulator: "RetroArch".into(),
        profile: "native".into(),
        core: Some("snes9x".into()),
        ..Default::default()
    }
}

fn file_name(record: &SessionRecord) -> String {
    format!(
        "{:012}-{:09}-{}.json",
        record.requested_unix, record.requested_order, record.session_id
    )
}

/// Rewrites a record as the journal would after it settled.
fn settle(root: &Path, record: &SessionRecord, state: SessionState, end: Option<SessionEnd>) {
    let mut record = record.clone();
    record.state = state;
    record.started_unix = Some(record.requested_unix);
    record.ended_unix = Some(record.requested_unix + 90);
    record.end = end;
    fs::write(
        root.join("sessions").join(file_name(&record)),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let _ = fs::remove_file(root.join("sessions-open").join(file_name(&record)));
}

fn record_files(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join("sessions"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().into_string().unwrap())
        .filter(|name| is_record_name(name))
        .collect();
    names.sort();
    names
}

fn finished(journal: &SessionJournal, root: &Path, id: i64) -> SessionRecord {
    let record = journal
        .request(game(id, "Game"), retroarch(), Vec::new())
        .unwrap();
    settle(root, &record, SessionState::Ended, Some(SessionEnd::Clean));
    record
}

#[test]
fn recording_is_on_by_default_and_each_launch_becomes_an_entry() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    assert!(history.is_enabled());
    // Nothing recorded yet, and reading creates nothing.
    assert!(history.recent(10).is_empty());
    assert!(!dir.path().join("sessions").exists());

    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let played = journal
        .request(game(7, "Manhunt"), retroarch(), Vec::new())
        .unwrap();
    settle(
        dir.path(),
        &played,
        SessionState::Ended,
        Some(SessionEnd::Clean),
    );
    let failed = journal
        .request(game(8, "Okami"), retroarch(), Vec::new())
        .unwrap();
    journal
        .mark_never_started(&failed.session_id, "no core")
        .unwrap();

    let entries = history.recent(10);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].title, "Okami");
    assert_eq!(entries[0].outcome, PlayOutcome::FailedToStart);
    assert_eq!(entries[1].library_id, Some(7));
    assert_eq!(entries[1].emulator, "RetroArch");
    assert_eq!(entries[1].core.as_deref(), Some("snes9x"));
    assert_eq!(entries[1].outcome, PlayOutcome::Exited);
    assert_eq!(entries[1].duration_seconds, Some(90));
}

#[test]
fn switched_off_nothing_new_is_recorded_and_what_is_stored_stays() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    finished(&journal, dir.path(), 1);

    history.set_enabled(false).unwrap();
    assert!(!history.is_enabled());
    // Idempotent.
    history.set_enabled(false).unwrap();
    assert_eq!(
        journal.request(game(2, "Other"), retroarch(), Vec::new()),
        Err(ContinuityError::Refused(RECORDING_OFF.to_string()))
    );
    assert_eq!(record_files(dir.path()).len(), 1);
    assert_eq!(history.recent(10).len(), 1);

    history.set_enabled(true).unwrap();
    assert!(history.is_enabled());
    history.set_enabled(true).unwrap();
    journal
        .request(game(2, "Other"), retroarch(), Vec::new())
        .unwrap();
    assert_eq!(record_files(dir.path()).len(), 2);
}

#[test]
fn an_unreadable_switch_counts_as_off_and_a_foreign_one_is_not_removed() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    // A folder where the switch file would be: still "off", and switching
    // on refuses rather than remove something EmuWiz did not make.
    fs::create_dir(dir.path().join(RECORDING_OFF_MARKER)).unwrap();
    assert!(!history.is_enabled());
    assert!(matches!(
        history.set_enabled(true),
        Err(ContinuityError::Refused(_))
    ));
    assert!(dir.path().join(RECORDING_OFF_MARKER).is_dir());
}

#[test]
fn clearing_removes_finished_records_only() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    for id in 0..3 {
        finished(&journal, dir.path(), id);
    }
    let running = journal
        .request(game(9, "Running"), retroarch(), Vec::new())
        .unwrap();
    history.set_enabled(false).unwrap();

    // Things that are not records, inside and beside the folder.
    let sessions = dir.path().join("sessions");
    fs::write(sessions.join("notes.txt"), b"keep").unwrap();
    let target = outside.path().join("precious.json");
    fs::write(&target, br#"{"state":"ended"}"#).unwrap();
    let linked = "000000000001-000000001-0123456789abcdef.json";
    std::os::unix::fs::symlink(&target, sessions.join(linked)).unwrap();
    fs::create_dir(sessions.join("000000000002-000000001-0123456789abcdef.json")).unwrap();
    fs::write(dir.path().join("installation.json"), b"{}").unwrap();

    let summary = history.summary();
    assert_eq!(summary.clearable, 3);
    assert_eq!(summary.open, 1);

    let outcome = history.clear().unwrap();
    assert_eq!(outcome.removed, 3);
    assert_eq!(outcome.kept_open, 1);
    assert_eq!(outcome.failed, 0);
    assert_eq!(
        record_files(dir.path()),
        vec![
            "000000000001-000000001-0123456789abcdef.json".to_string(),
            "000000000002-000000001-0123456789abcdef.json".to_string(),
            file_name(&running),
        ]
    );
    assert!(sessions.join(linked).is_symlink());
    assert_eq!(fs::read(&target).unwrap(), br#"{"state":"ended"}"#);
    assert_eq!(fs::read(sessions.join("notes.txt")).unwrap(), b"keep");
    assert!(dir.path().join("installation.json").exists());
    // The switch is not history.
    assert!(!history.is_enabled());
    // The running game's session carries on.
    assert_eq!(
        journal.get(&running.session_id).unwrap().state,
        SessionState::Requested
    );
    // No staging file is left behind.
    assert!(fs::read_dir(&sessions).unwrap().flatten().all(|entry| {
        !entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGED_PREFIX)
    }));
    assert_eq!(history.clear().unwrap().removed, 0);
}

#[test]
fn clearing_nothing_recorded_is_not_an_error_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path().join("save-continuity"));
    assert_eq!(history.clear().unwrap(), ClearOutcome::default());
    assert_eq!(history.summary(), HistorySummary::default());
    assert!(!dir.path().join("save-continuity").exists());
}

#[test]
fn the_bound_removes_the_oldest_finished_records_and_never_an_open_one() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    // The oldest is still open (EmuWiz closed during the game).
    let oldest_open = journal
        .request(game(0, "Open"), retroarch(), Vec::new())
        .unwrap();
    let mut finished_records = Vec::new();
    for id in 1..=5 {
        finished_records.push(finished(&journal, dir.path(), id));
    }
    let history = PlayHistory::at(dir.path()).with_limits(PlayHistoryLimits {
        max_records: 3,
        max_bytes: u64::MAX,
    });
    assert_eq!(history.trim().unwrap(), 3);
    let left = record_files(dir.path());
    assert_eq!(
        left,
        vec![
            file_name(&oldest_open),
            file_name(&finished_records[3]),
            file_name(&finished_records[4]),
        ]
    );
    // Within limits now: nothing more goes.
    assert_eq!(history.trim().unwrap(), 0);

    // A byte limit is honoured the same way.
    let tight = PlayHistory::at(dir.path()).with_limits(PlayHistoryLimits {
        max_records: usize::MAX,
        max_bytes: 1,
    });
    assert_eq!(tight.trim().unwrap(), 2);
    assert_eq!(record_files(dir.path()), vec![file_name(&oldest_open)]);
}

#[test]
fn a_new_record_brings_the_store_back_within_the_default_limit() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let max = PlayHistoryLimits::default().max_records;
    // Old finished records written straight to disk, at the limit.
    let template = journal
        .request(game(1, "Old"), retroarch(), Vec::new())
        .unwrap();
    settle(
        dir.path(),
        &template,
        SessionState::Ended,
        Some(SessionEnd::Clean),
    );
    for index in 1..max {
        let mut old = template.clone();
        old.requested_unix = index as i64;
        old.session_id = format!("{index:016x}");
        settle(
            dir.path(),
            &old,
            SessionState::Ended,
            Some(SessionEnd::Clean),
        );
    }
    assert_eq!(record_files(dir.path()).len(), max);
    let newest = journal
        .request(game(2, "New"), retroarch(), Vec::new())
        .unwrap();
    let left = record_files(dir.path());
    assert_eq!(left.len(), max);
    assert!(left.contains(&file_name(&newest)));
    // The oldest went.
    assert!(!left.iter().any(|name| name.starts_with("000000000001-")));
}

#[test]
fn damaged_and_partial_files_never_break_reading_recording_or_clearing() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    finished(&journal, dir.path(), 1);
    let sessions = dir.path().join("sessions");
    let damaged = "000000000003-000000000-00000000000000aa.json";
    fs::write(sessions.join(damaged), b"{\"state\":\"ended\", trunc").unwrap();
    // A work file an interrupted write left (the journal's own naming).
    let part = ".000000000004-000000000-00000000000000bb.json.1-0.part";
    fs::write(sessions.join(part), b"{").unwrap();

    let history = PlayHistory::at(dir.path());
    assert_eq!(history.recent(10).len(), 1);
    let summary = history.summary();
    assert_eq!(summary.unreadable, 1);
    assert_eq!(summary.clearable, 2);
    // Recording carries on.
    journal
        .request(game(2, "Next"), retroarch(), Vec::new())
        .unwrap();
    assert_eq!(history.recent(10).len(), 2);

    let outcome = history.clear().unwrap();
    assert_eq!(outcome.removed, 2);
    assert!(!sessions.join(damaged).exists());
    // Not a record name: left alone.
    assert!(sessions.join(part).exists());
}

#[test]
fn an_open_record_from_a_newer_build_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let newer = "000000000005-000000000-00000000000000cc.json";
    fs::write(
        sessions.join(newer),
        br#"{"format_version":2,"state":"started","something_new":true}"#,
    )
    .unwrap();
    let outcome = PlayHistory::at(dir.path()).clear().unwrap();
    assert_eq!(outcome.kept_open, 1);
    assert!(sessions.join(newer).exists());
}

#[test]
fn a_record_in_a_state_this_build_does_not_know_is_kept_as_open() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let newer = "000000000006-000000000-00000000000000dd.json";
    fs::write(
        sessions.join(newer),
        br#"{"format_version":2,"state":"suspended"}"#,
    )
    .unwrap();
    let history = PlayHistory::at(dir.path());
    let outcome = history.clear().unwrap();
    assert_eq!(outcome.kept_open, 1);
    history.trim().unwrap();
    assert!(sessions.join(newer).exists());
}

#[test]
fn a_staged_copy_left_by_an_interrupted_clear_is_not_listed() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let done = finished(&journal, dir.path(), 3);
    let sessions = dir.path().join("sessions");
    let staged = format!("{STAGED_PREFIX}1-0-{}", file_name(&done));
    fs::rename(sessions.join(file_name(&done)), sessions.join(&staged)).unwrap();
    assert!(PlayHistory::at(dir.path()).recent(10).is_empty());
}

#[test]
fn a_removal_interrupted_after_staging_is_settled_next_time() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let open = journal
        .request(game(1, "Open"), retroarch(), Vec::new())
        .unwrap();
    let done = finished(&journal, dir.path(), 2);
    let sessions = dir.path().join("sessions");
    let staged_open = format!("{STAGED_PREFIX}1-0-{}", file_name(&open));
    let staged_done = format!("{STAGED_PREFIX}1-1-{}", file_name(&done));
    fs::rename(sessions.join(file_name(&open)), sessions.join(&staged_open)).unwrap();
    fs::rename(sessions.join(file_name(&done)), sessions.join(&staged_done)).unwrap();

    PlayHistory::at(dir.path()).trim().unwrap();
    // The open session is back under its own name; the finished one is gone.
    assert_eq!(record_files(dir.path()), vec![file_name(&open)]);
    assert!(!sessions.join(&staged_open).exists());
    assert!(!sessions.join(&staged_done).exists());
}

#[test]
fn two_launches_recording_at_once_while_the_store_is_trimmed_lose_nothing_open() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let workers: Vec<_> = (0..2)
        .map(|worker| {
            let root = root.clone();
            std::thread::spawn(move || {
                let journal = SessionJournal::open(&root, "device-a").unwrap();
                (0..20)
                    .map(|index| {
                        journal
                            .request(game(worker * 100 + index, "Game"), retroarch(), Vec::new())
                            .unwrap()
                            .session_id
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let trimmer = {
        let root = root.clone();
        std::thread::spawn(move || {
            let history = PlayHistory::at(&root).with_limits(PlayHistoryLimits {
                max_records: 1,
                max_bytes: 1,
            });
            for _ in 0..50 {
                let _ = history.trim();
                let _ = history.clear();
            }
        })
    };
    let ids: Vec<String> = workers
        .into_iter()
        .flat_map(|worker| worker.join().unwrap())
        .collect();
    trimmer.join().unwrap();
    // Every launch is still open, so every record is still there.
    let journal = SessionJournal::open(&root, "device-a").unwrap();
    assert_eq!(ids.len(), 40);
    for id in &ids {
        assert_eq!(journal.get(id).unwrap().state, SessionState::Requested);
    }
    assert_eq!(record_files(&root).len(), 40);
}

#[test]
fn recently_played_is_one_entry_per_game_that_started() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let first = journal
        .request(game(1, "Alpha"), retroarch(), Vec::new())
        .unwrap();
    settle(
        dir.path(),
        &first,
        SessionState::Ended,
        Some(SessionEnd::Clean),
    );
    let other = journal
        .request(game(2, "Beta"), retroarch(), Vec::new())
        .unwrap();
    settle(dir.path(), &other, SessionState::EndNotSeen, None);
    let again = journal
        .request(game(1, "Alpha"), retroarch(), Vec::new())
        .unwrap();
    settle(
        dir.path(),
        &again,
        SessionState::Ended,
        Some(SessionEnd::Clean),
    );
    let failed = journal
        .request(game(3, "Gamma"), retroarch(), Vec::new())
        .unwrap();
    journal
        .mark_never_started(&failed.session_id, "no core")
        .unwrap();

    let recent = PlayHistory::at(dir.path()).recently_played(10);
    let ids: Vec<_> = recent.iter().map(|entry| entry.library_id).collect();
    assert_eq!(ids, vec![Some(1), Some(2)]);
    assert_eq!(recent[0].session_id, again.session_id);
    assert_eq!(recent[1].outcome, PlayOutcome::EndNotSeen);
}

#[test]
fn record_names_are_recognised_exactly() {
    assert!(is_record_name(
        "000000000001-000000002-0123456789abcdef.json"
    ));
    for name in [
        "000000000001-000000002-0123456789abcdef.json.part",
        ".000000000001-000000002-0123456789abcdef.json",
        "00000000001-000000002-0123456789abcdef.json",
        "000000000001-000000002-0123456789abcdeg.json",
        "000000000001-000000002-0123456789abcdef-x.json",
        "installation.json",
        "../000000000001-000000002-0123456789abcdef.json",
    ] {
        assert!(!is_record_name(name), "{name}");
    }
    assert_eq!(
        staged_original(".clearing-12-3-000000000001-000000002-0123456789abcdef.json"),
        Some("000000000001-000000002-0123456789abcdef.json")
    );
    assert_eq!(staged_original(".clearing-12-3-notes.json"), None);
}
