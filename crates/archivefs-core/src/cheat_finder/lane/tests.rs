//! The lane with a fake session: no RetroArch, no process, no bus.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::*;

#[derive(Default)]
struct Seen {
    closed: AtomicUsize,
    commands: Mutex<Vec<String>>,
}

#[derive(Default, Clone)]
struct Behaviour {
    /// The child "exits by itself" after this many commands.
    exit_after: Option<usize>,
    /// Answers carry a round 5 too high.
    wrong_round: bool,
    /// `run` panics.
    panics: bool,
    /// `close` panics.
    close_panics: bool,
    /// `child_exited` panics (outside `run`).
    exited_panics: bool,
    /// `run` waits this long before answering.
    slow: Option<Duration>,
}

struct Fake {
    seen: Arc<Seen>,
    how: Behaviour,
    round: u64,
    ran: usize,
    exited: Arc<AtomicBool>,
}

fn scan(round: u64) -> Reply {
    Reply {
        text: format!("round {round}"),
        json: json!({"event": "scan", "round": round}),
    }
}

impl LaneSession for Fake {
    fn started(&self) -> Reply {
        scan(0)
    }
    fn owned_paths(&self) -> Vec<PathBuf> {
        vec![PathBuf::from("/fake/session-1")]
    }
    fn run(&mut self, cmd: &Command) -> Result<Reply, String> {
        // A new search, as the real finder: round 0. Every test starts one
        // first, so it is answered before (and is not counted by) the
        // faults below.
        if matches!(cmd, Command::Start { .. }) {
            self.round = 0;
            return Ok(scan(0));
        }
        self.seen.commands.lock().unwrap().push(format!("{cmd:?}"));
        if self.how.panics {
            panic!("fake finder failure");
        }
        if let Some(wait) = self.how.slow {
            thread::sleep(wait);
        }
        self.ran += 1;
        if self.how.exit_after.is_some_and(|n| self.ran >= n) {
            self.exited.store(true, Ordering::SeqCst);
        }
        let round = match cmd {
            Command::Undo => {
                let Some(r) = self.round.checked_sub(1) else {
                    return Err("Nothing to take back".into());
                };
                self.round = r;
                r
            }
            Command::List(_) => self.round,
            Command::Compare(_) => {
                self.round += 1;
                self.round
            }
            _ => {
                return Ok(Reply {
                    text: "ok".into(),
                    json: json!({"event": "other"}),
                });
            }
        };
        Ok(scan(if self.how.wrong_round {
            round + 5
        } else {
            round
        }))
    }
    fn child_exited(&mut self) -> bool {
        if self.how.exited_panics {
            panic!("fake exit check failure");
        }
        self.exited.load(Ordering::SeqCst)
    }
    fn close(self) -> Reply {
        self.seen.closed.fetch_add(1, Ordering::SeqCst);
        if self.how.close_panics {
            panic!("fake close failure");
        }
        Reply {
            text: "closed".into(),
            json: json!({"event": "closed", "scratch_removed": true}),
        }
    }
}

fn lane_with(session: u64, how: Behaviour) -> (FinderLane, Arc<Seen>, Arc<AtomicBool>) {
    let seen = Arc::new(Seen::default());
    let exited = Arc::new(AtomicBool::new(false));
    let fake = Fake {
        seen: Arc::clone(&seen),
        how,
        round: 0,
        ran: 0,
        exited: Arc::clone(&exited),
    };
    let lane = FinderLane::start_with(session, move || Ok(fake), || {});
    (lane, seen, exited)
}

/// Waits (bounded) for the next accepted event, one at a time, so an
/// event that arrives together with another is never lost.
fn next(lane: &mut FinderLane) -> LaneEvent {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = lane.events.recv_timeout(left).expect("no event arrived");
        if let Some(event) = lane.accept(event) {
            return event;
        }
    }
}

/// The session has started and a search is under way (round 0), as in
/// use: the real finder answers nothing before `start`.
fn started(lane: &mut FinderLane) {
    assert!(matches!(next(lane), LaneEvent::Started { session: 7, .. }));
    lane.send(start_search()).unwrap();
    let LaneEvent::Answer { result, .. } = next(lane) else {
        panic!("expected the start's answer");
    };
    assert_eq!(result.unwrap().json["round"], 0);
}

fn start_search() -> Command {
    script::parse_line("start u8 unknown", None)
        .unwrap()
        .unwrap()
}

fn compare() -> Command {
    script::parse_line("decreased", Some(archivefs_memscan::ValueType::U8))
        .unwrap()
        .unwrap()
}

use super::super::script;

fn wait_closed(seen: &Seen, times: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.closed.load(Ordering::SeqCst) < times {
        assert!(Instant::now() < deadline, "the session was not closed");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_session_starts_answers_and_closes_the_normal_way() {
    let (mut lane, seen, _) = lane_with(7, Behaviour::default());
    assert!(lane.busy());
    let LaneEvent::Started { reply, owned, .. } = next(&mut lane) else {
        panic!("expected Started");
    };
    assert_eq!(reply.json["round"], 0);
    assert_eq!(owned, [PathBuf::from("/fake/session-1")]);
    assert!(!lane.busy());
    lane.send(start_search()).unwrap();
    assert!(matches!(next(&mut lane), LaneEvent::Answer { .. }));

    let request = lane.send(compare()).unwrap();
    let LaneEvent::Answer {
        request: answered,
        result,
        ..
    } = next(&mut lane)
    else {
        panic!("expected Answer");
    };
    assert_eq!(answered, request);
    assert_eq!(result.unwrap().json["round"], 1);

    lane.close();
    let LaneEvent::Ended { why, closing, .. } = next(&mut lane) else {
        panic!("expected Ended");
    };
    assert_eq!(why, EndReason::Asked);
    assert_eq!(closing.json["scratch_removed"], true);
    assert!(lane.ended());
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    assert_eq!(lane.send(Command::List(5)), Err(Refused::Ended));
}

#[test]
fn a_send_after_close_is_refused_and_never_ends_the_lane() {
    let (mut lane, seen, _) = lane_with(
        7,
        Behaviour {
            slow: Some(Duration::from_millis(300)),
            ..Behaviour::default()
        },
    );
    started(&mut lane);
    // A request is out when Stop is pressed.
    lane.send(Command::List(5)).unwrap();
    lane.close();
    assert_eq!(lane.send(Command::List(5)), Err(Refused::Closing));
    assert!(!lane.ended());
    // The answer already on its way still arrives; the lane is not ended
    // by it, and still sends nothing.
    assert!(matches!(next(&mut lane), LaneEvent::Answer { .. }));
    assert!(!lane.ended());
    assert_eq!(lane.send(Command::List(5)), Err(Refused::Closing));
    // Only the reported end ends it, after the close has run once.
    let LaneEvent::Ended { why, .. } = next(&mut lane) else {
        panic!("expected Ended");
    };
    assert_eq!(why, EndReason::Asked);
    assert!(lane.ended());
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    assert_eq!(seen.commands.lock().unwrap().len(), 1);
    assert_eq!(lane.send(Command::List(5)), Err(Refused::Ended));
}

#[test]
fn closing_while_it_starts_refuses_sends_until_the_reported_end() {
    let (mut lane, seen, _) = lane_with(7, Behaviour::default());
    lane.close();
    assert_eq!(lane.send(start_search()), Err(Refused::Closing));
    assert!(!lane.ended());
    loop {
        match next(&mut lane) {
            LaneEvent::Started { .. } => assert!(!lane.ended()),
            LaneEvent::Ended { .. } => break,
            other => panic!("{other:?}"),
        }
    }
    assert!(lane.ended());
    wait_closed(&seen, 1);
}

#[test]
fn a_lane_whose_thread_could_not_start_reports_a_failed_start() {
    let (events_tx, events) = mpsc::channel();
    let (to_worker, _msgs) = mpsc::channel();
    let mut lane = FinderLane {
        session: 7,
        next_request: 1,
        waiting: None,
        last_round: None,
        started: false,
        ended: false,
        to_worker: Some(to_worker),
        events,
        stale: 0,
    };
    lane.not_spawned(&events_tx);
    drop(events_tx);
    // Not ended until the report is read; nothing can be sent.
    assert!(!lane.ended());
    assert_eq!(lane.send(start_search()), Err(Refused::Closing));
    let got = lane.poll();
    assert!(
        matches!(
            got.as_slice(),
            [LaneEvent::StartFailed { session: 7, failure }] if failure.closing.is_none()
        ),
        "{got:?}"
    );
    assert!(lane.ended());
    assert!(lane.poll().is_empty());
}

#[test]
fn a_send_to_a_gone_thread_is_refused_and_poll_reports_the_end() {
    let (events_tx, events) = mpsc::channel::<LaneEvent>();
    let (to_worker, msgs) = mpsc::channel();
    drop(msgs);
    drop(events_tx);
    let mut lane = FinderLane {
        session: 7,
        next_request: 1,
        waiting: None,
        last_round: None,
        started: true,
        ended: false,
        to_worker: Some(to_worker),
        events,
        stale: 0,
    };
    assert_eq!(lane.send(Command::List(5)), Err(Refused::Ended));
    // The send does not end the lane; only the reported end does.
    assert!(!lane.ended());
    let got = lane.poll();
    assert!(
        matches!(
            got.as_slice(),
            [LaneEvent::Ended {
                why: EndReason::Failed,
                ..
            }]
        ),
        "{got:?}"
    );
    assert!(lane.ended());
}

#[test]
fn one_request_at_a_time_and_quit_is_not_a_request() {
    let (mut lane, _, _) = lane_with(
        7,
        Behaviour {
            slow: Some(Duration::from_millis(200)),
            ..Behaviour::default()
        },
    );
    assert_eq!(lane.send(Command::List(5)), Err(Refused::Starting));
    started(&mut lane);
    assert_eq!(lane.send(Command::Quit), Err(Refused::UseClose));
    lane.send(Command::List(5)).unwrap();
    assert!(lane.busy());
    assert_eq!(lane.send(Command::Undo), Err(Refused::Busy));
    assert!(matches!(next(&mut lane), LaneEvent::Answer { .. }));
    assert!(!lane.busy());
}

#[test]
fn an_answer_for_the_wrong_round_is_never_used() {
    let (mut lane, _, _) = lane_with(
        7,
        Behaviour {
            wrong_round: true,
            ..Behaviour::default()
        },
    );
    started(&mut lane);
    lane.send(compare()).unwrap();
    let LaneEvent::Answer { result, .. } = next(&mut lane) else {
        panic!("expected Answer");
    };
    let problem = result.unwrap_err();
    assert!(problem.contains("wrong round"), "{problem}");
    assert!(problem.contains("expected 1, got 6"), "{problem}");
    assert_eq!(lane.stale_dropped(), 1);
}

#[test]
fn rounds_are_followed_through_answers_undo_and_list() {
    let (mut lane, _, _) = lane_with(7, Behaviour::default());
    started(&mut lane);
    for (cmd, round) in [
        (compare(), 1),
        (compare(), 2),
        (Command::Undo, 1),
        (Command::List(5), 1),
        (compare(), 2),
    ] {
        lane.send(cmd).unwrap();
        let LaneEvent::Answer { result, .. } = next(&mut lane) else {
            panic!("expected Answer");
        };
        assert_eq!(result.unwrap().json["round"], round);
    }
    assert_eq!(lane.stale_dropped(), 0);
}

#[test]
fn events_of_another_session_or_request_are_dropped() {
    let (mut lane, _, _) = lane_with(7, Behaviour::default());
    started(&mut lane);
    // Another session's events.
    assert_eq!(
        lane.accept(LaneEvent::Answer {
            session: 6,
            request: 1,
            result: Ok(scan(1)),
        }),
        None
    );
    assert_eq!(
        lane.accept(LaneEvent::Ended {
            session: 6,
            why: EndReason::Asked,
            closing: scan(0),
        }),
        None
    );
    assert!(!lane.ended());
    // An answer nobody is waiting for.
    assert_eq!(
        lane.accept(LaneEvent::Answer {
            session: 7,
            request: 1,
            result: Ok(scan(1)),
        }),
        None
    );
    // An answer to an older request.
    let request = lane.send(Command::List(5)).unwrap();
    assert_eq!(
        lane.accept(LaneEvent::Answer {
            session: 7,
            request: request + 100,
            result: Ok(scan(0)),
        }),
        None
    );
    assert_eq!(lane.stale_dropped(), 4);
    // The real answer still gets through.
    assert!(matches!(next(&mut lane), LaneEvent::Answer { request: r, .. } if r == request));
}

#[test]
fn a_child_that_exits_by_itself_is_closed_the_normal_way() {
    let (mut lane, seen, exited) = lane_with(7, Behaviour::default());
    started(&mut lane);
    exited.store(true, Ordering::SeqCst);
    let LaneEvent::Ended { why, .. } = next(&mut lane) else {
        panic!("expected Ended");
    };
    assert_eq!(why, EndReason::ChildExited);
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn a_child_that_exits_during_a_request_is_closed_after_the_answer() {
    let (mut lane, seen, _) = lane_with(
        7,
        Behaviour {
            exit_after: Some(1),
            ..Behaviour::default()
        },
    );
    started(&mut lane);
    lane.send(Command::List(5)).unwrap();
    assert!(matches!(next(&mut lane), LaneEvent::Answer { .. }));
    let LaneEvent::Ended { why, .. } = next(&mut lane) else {
        panic!("expected Ended");
    };
    assert_eq!(why, EndReason::ChildExited);
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn dropping_the_lane_still_closes_the_session() {
    let (mut lane, seen, _) = lane_with(7, Behaviour::default());
    started(&mut lane);
    drop(lane);
    wait_closed(&seen, 1);
}

#[test]
fn dropping_the_lane_while_it_starts_still_closes_the_session() {
    let (lane, seen, _) = lane_with(7, Behaviour::default());
    drop(lane);
    wait_closed(&seen, 1);
}

#[test]
fn a_failure_while_answering_closes_the_session() {
    let (mut lane, seen, _) = lane_with(
        7,
        Behaviour {
            panics: true,
            ..Behaviour::default()
        },
    );
    started(&mut lane);
    lane.send(Command::List(5)).unwrap();
    let LaneEvent::Answer { result, .. } = next(&mut lane) else {
        panic!("expected Answer");
    };
    assert!(result.unwrap_err().contains("stopped unexpectedly"));
    let LaneEvent::Ended { why, .. } = next(&mut lane) else {
        panic!("expected Ended");
    };
    assert_eq!(why, EndReason::Failed);
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn a_failure_while_closing_says_nothing_was_deleted() {
    let (mut lane, _, _) = lane_with(
        7,
        Behaviour {
            close_panics: true,
            ..Behaviour::default()
        },
    );
    started(&mut lane);
    let closing = lane.shutdown(Duration::from_secs(10)).unwrap();
    assert!(
        closing.text.contains("nothing was deleted"),
        "{}",
        closing.text
    );
}

#[test]
fn a_crash_during_start_is_reported_as_kept_never_as_nothing_started() {
    let mut lane = FinderLane::start_with(
        7,
        || -> Result<Fake, StartFailure> { panic!("crash while starting") },
        || {},
    );
    let LaneEvent::StartFailed { failure, .. } = next(&mut lane) else {
        panic!("expected StartFailed");
    };
    let closing = failure.closing.expect("a closing note");
    assert_eq!(closing.json["scratch_removed"], false);
    assert_eq!(closing.text, STARTER_PANIC_NOTICE);
    assert!(closing.text.contains("may still be running"));
    assert!(lane.ended());
}

#[test]
fn a_start_failure_ends_the_lane_without_closing_anything() {
    let mut lane = FinderLane::start_with(
        7,
        || -> Result<Fake, StartFailure> {
            Err(StartFailure {
                reason: "no core".into(),
                closing: None,
                diagnostics: None,
                kept_log: None,
            })
        },
        || {},
    );
    let LaneEvent::StartFailed { failure, .. } = next(&mut lane) else {
        panic!("expected StartFailed");
    };
    assert_eq!(failure.reason, "no core");
    assert!(lane.ended());
    assert_eq!(lane.send(Command::List(5)), Err(Refused::Ended));
}

#[test]
fn shutdown_waits_for_the_normal_close_and_returns_its_reply() {
    let (mut lane, seen, _) = lane_with(7, Behaviour::default());
    started(&mut lane);
    let closing = lane.shutdown(close_wait()).unwrap();
    assert_eq!(closing.text, "closed");
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn shutdown_waits_for_a_running_request_then_closes() {
    let (mut lane, seen, _) = lane_with(
        7,
        Behaviour {
            slow: Some(Duration::from_millis(300)),
            ..Behaviour::default()
        },
    );
    started(&mut lane);
    lane.send(Command::List(5)).unwrap();
    let closing = lane.shutdown(close_wait()).unwrap();
    assert_eq!(closing.text, "closed");
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    assert_eq!(seen.commands.lock().unwrap().len(), 1);
}

#[test]
fn close_wait_covers_both_quits_the_sigterm_and_the_bus() {
    assert!(
        close_wait()
            > 2 * DEFAULT_REPLY_TIMEOUT
                + FinderLaunch::DEFAULT_QUIT_WAIT
                + FinderLaunch::DEFAULT_TERM_WAIT
                + BUS_TERM_WAIT
    );
}

#[test]
fn a_panic_outside_run_still_closes_the_session_once() {
    let (mut lane, seen, _) = lane_with(
        31,
        Behaviour {
            exited_panics: true,
            ..Behaviour::default()
        },
    );
    // The first idle check panics: the lane ends as failed, closed once.
    let why = loop {
        if let LaneEvent::Ended { why, .. } = next(&mut lane) {
            break why;
        }
    };
    assert_eq!(why, EndReason::Failed);
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    assert!(lane.ended() && !lane.busy());
}

#[test]
fn a_lane_whose_thread_is_gone_without_a_word_ends_as_failed() {
    let (events_tx, events) = mpsc::channel();
    drop(events_tx);
    let mut lane = FinderLane {
        session: 7,
        next_request: 1,
        waiting: None,
        last_round: None,
        started: true,
        ended: false,
        to_worker: None,
        events,
        stale: 0,
    };
    let got = lane.poll();
    assert!(
        matches!(
            got.as_slice(),
            [LaneEvent::Ended {
                session: 7,
                why: EndReason::Failed,
                ..
            }]
        ),
        "{got:?}"
    );
    assert!(lane.ended() && !lane.busy());
    assert!(lane.poll().is_empty());
}

fn real(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().canonicalize().unwrap()
}

#[test]
fn leftovers_lists_only_finder_folders_and_never_changes_them() {
    let scratch = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let (s, r) = (real(&scratch), real(&runtime));
    std::fs::create_dir(s.join("session-aaaa")).unwrap();
    std::fs::write(s.join("session-aaaa").join(MARKER), b"").unwrap();
    std::fs::create_dir(s.join("session-bbbb")).unwrap();
    std::fs::create_dir(s.join("session-mine")).unwrap();
    std::fs::create_dir(s.join("other")).unwrap();
    std::fs::write(s.join("session-file"), b"").unwrap();
    std::os::unix::fs::symlink(s.join("other"), s.join("session-link")).unwrap();
    std::fs::create_dir(r.join("ewz-1234abcd")).unwrap();
    std::fs::create_dir(r.join("ewz-mine0000")).unwrap();
    std::fs::create_dir(r.join("pulse")).unwrap();
    let before = listing(&s) + &listing(&r);

    let owned = [s.join("session-mine"), r.join("ewz-mine0000")];
    let found = leftovers(&s, Some(&r), &owned).unwrap();
    assert_eq!(
        found,
        [
            Leftover::ScratchSession {
                path: s.join("session-aaaa"),
                marked: true,
            },
            Leftover::ScratchSession {
                path: s.join("session-bbbb"),
                marked: false,
            },
            Leftover::BusFolder {
                path: r.join("ewz-1234abcd"),
            },
        ]
    );
    assert_eq!(listing(&s) + &listing(&r), before);
}

#[test]
fn leftovers_of_missing_folders_are_none() {
    let scratch = tempfile::tempdir().unwrap();
    let gone = real(&scratch).join("not-there");
    assert_eq!(leftovers(&gone, Some(&gone), &[]).unwrap(), []);
    assert_eq!(leftovers(&gone, None, &[]).unwrap(), []);
}

/// Every name under `dir`, recursively, without following links.
fn listing(dir: &Path) -> String {
    let mut names = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let entry = entry.unwrap();
            names.push(entry.path().display().to_string());
            if entry.file_type().unwrap().is_dir() {
                todo.push(entry.path());
            }
        }
    }
    names.sort();
    names.join("\n")
}
