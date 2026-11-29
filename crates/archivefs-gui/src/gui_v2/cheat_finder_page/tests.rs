//! The page's state machine, without a window or a session.

use std::path::{Path, PathBuf};

use archivefs_core::cheat_finder::finder::{Mode, Reply, StartFailure};
use archivefs_core::cheat_finder::lane::{EndReason, LaneEvent};
use archivefs_core::cheat_finder::script::{Command, parse_line};
use serde_json::json;

use super::*;

const LIB: &str = "/usr/lib/x86_64-linux-gnu/libretro";

fn core(name: &str) -> PathBuf {
    Path::new(LIB).join(format!("{name}_libretro.so"))
}

fn spectrum_page() -> FinderPage {
    FinderPage::new(7, Availability::for_launch(&core("fuse"), &[]))
}

fn scan(
    round: u64,
    survivors: u64,
    rounds: &[(&str, u64)],
    candidates: serde_json::Value,
) -> Reply {
    Reply {
        text: format!("{survivors} places"),
        json: json!({
            "event": "scan",
            "round": round,
            "survivors": survivors,
            "undo_available": round > 0,
            "candidates": candidates,
            "rounds": rounds
                .iter()
                .enumerate()
                .map(|(i, (c, n))| json!({"round": i, "command": c, "survivors": n}))
                .collect::<Vec<_>>(),
        }),
    }
}

fn ok(text: &str) -> Reply {
    Reply {
        text: text.into(),
        json: json!({"event": text}),
    }
}

fn answer(session: u64, reply: Reply) -> LaneEvent {
    LaneEvent::Answer {
        session,
        request: 1,
        result: Ok(reply),
    }
}

fn cmd(line: &str) -> Command {
    parse_line(line, None).unwrap().unwrap()
}

/// Session `session` starts: the page resumes the game by itself (the
/// start leaves it paused), and Setup shows it running once confirmed.
fn set_up(page: &mut FinderPage, session: u64) {
    let follow = page.on_event(LaneEvent::Started {
        session,
        reply: ok("started"),
        owned: Vec::new(),
    });
    assert_eq!(follow, Some(Effect::Send(Command::Play)));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_line(), "Game: resuming…");
    page.on_event(answer(session, ok("play")));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_state, GameState::Running);
}

/// A page whose session 3 has started and taken its first snapshot (round
/// 0, 48,769 places) and is playing.
fn playing() -> FinderPage {
    let mut page = spectrum_page();
    assert!(matches!(
        page.act(Action::Start),
        Some(Effect::Start { .. })
    ));
    page.started_as(3);
    set_up(&mut page, 3);
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u8 unknown")))
    );
    // The snapshot paused the game; the page lets it run again by itself.
    let follow = page.on_event(answer(
        3,
        scan(0, 48_769, &[("start u8 unknown", 48_769)], json!([])),
    ));
    assert_eq!(follow, Some(Effect::Send(Command::Play)));
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.screen, Screen::Playing);
    page
}

#[test]
fn the_profile_comes_from_the_launched_core_and_is_never_better_than_it() {
    // Fuse: 48K first, 128K offered.
    let Availability::Search { profile, other, .. } = Availability::for_launch(&core("fuse"), &[])
    else {
        panic!("fuse searches");
    };
    assert!(profile.id.contains("48k"), "{}", profile.id);
    assert!(other.is_some_and(|o| o.id.contains("128k")));
    // mgba: not working yet, so neither search nor probe is offered; no
    // gambatte for a file that is not a Game Boy cartridge.
    let mgba = Availability::for_launch(&core("mgba"), b"not a cartridge");
    assert!(
        matches!(
            mgba,
            Availability::NotWorkingYet {
                alternative: None,
                ..
            }
        ),
        "{mgba:?}"
    );
    let mut page = FinderPage::new(1, mgba);
    assert_eq!(page.act(Action::Start), None);
    assert_eq!(page.profile, None);
    // Amiga: probe only; Atari ST: not supported; anything else: no profile.
    assert!(matches!(
        Availability::for_launch(&core("puae"), &[]),
        Availability::ProbeOnly { .. }
    ));
    assert!(matches!(
        Availability::for_launch(&core("hatari"), &[]),
        Availability::NotSupported { .. }
    ));
    assert_eq!(
        Availability::for_launch(&core("snes9x"), &[]),
        Availability::NoProfile
    );
}

#[test]
fn use_128k_switches_the_profile_before_the_start() {
    let mut page = spectrum_page();
    page.act(Action::UseOtherProfile);
    let Some(Effect::Start { profile, mode }) = page.act(Action::Start) else {
        panic!("start");
    };
    assert!(profile.id.contains("128k"), "{}", profile.id);
    assert_eq!(mode, Mode::Find);
}

#[test]
fn a_full_round_pauses_answers_and_resumes_with_one_request_at_a_time() {
    let mut page = playing();
    assert_eq!(
        page.act(Action::PauseAndAnswer),
        Some(Effect::Send(Command::Pause))
    );
    // Only one request in flight: a second click does nothing.
    assert_eq!(page.act(Action::PauseAndAnswer), None);
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.screen, Screen::Answer);
    let sent = page.act(Action::Answer(Answer::WentDownByOne));
    let Some(Effect::Send(Command::Compare(_))) = sent else {
        panic!("{sent:?}");
    };
    let candidates = json!([
        {"address": "0x8000", "history": [5, 5], "down_by_one_each_time": false, "bank_known": true},
        {"address": "0x74d9", "history": [3, 2], "down_by_one_each_time": true, "bank_known": true},
    ]);
    page.on_event(answer(
        3,
        scan(
            1,
            6,
            &[("start u8 unknown", 48_769), ("decreased-by 1", 6)],
            candidates,
        ),
    ));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(
        page.result_line.as_deref(),
        Some("6 places left (was 48,769)")
    );
    assert_eq!(
        page.rounds
            .iter()
            .map(|r| r.answer.as_str())
            .collect::<Vec<_>>(),
        ["First snapshot", "Went down by exactly 1"]
    );
    // "Went down by exactly 1 each time" is listed first.
    assert_eq!(page.candidates[0].address, "0x74d9");
    assert!(page.candidates[0].down_by_one_each_time);
    assert_eq!(page.candidates[0].history, ["3", "2"]);
    assert_eq!(
        page.act(Action::KeepPlaying),
        Some(Effect::Send(Command::Play))
    );
}

#[test]
fn skip_resumes_with_no_scan() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.act(Action::Skip), Some(Effect::Send(Command::Play)));
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.screen, Screen::Playing);
    assert_eq!(page.rounds.len(), 1);
}

#[test]
fn undo_says_the_next_answer_covers_everything_since_the_check_before_it() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    page.on_event(answer(3, ok("pause")));
    page.act(Action::Answer(Answer::WentDown));
    page.on_event(answer(
        3,
        scan(
            1,
            65,
            &[("start u8 unknown", 48_769), ("decreased", 65)],
            json!([]),
        ),
    ));
    assert!(page.undo_available);
    assert_eq!(page.act(Action::Undo), Some(Effect::Send(Command::Undo)));
    page.on_event(answer(
        3,
        scan(0, 48_769, &[("start u8 unknown", 48_769)], json!([])),
    ));
    assert!(page.undone);
    assert!(UNDO_NOTE.contains("everything since the check before it"));
    assert_eq!(page.rounds.len(), 1);
    // The next answer clears the note.
    page.act(Action::KeepPlaying);
    page.on_event(answer(3, ok("play")));
    page.act(Action::PauseAndAnswer);
    page.on_event(answer(3, ok("pause")));
    page.act(Action::Answer(Answer::WentDown));
    page.on_event(answer(
        3,
        scan(
            1,
            65,
            &[("start u8 unknown", 48_769), ("decreased", 65)],
            json!([]),
        ),
    ));
    assert!(!page.undone);
}

#[test]
fn an_event_of_another_session_never_enters_this_search() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    // Session 2 (an earlier one) answers: ignored, still waiting.
    page.on_event(answer(2, scan(5, 1, &[("decreased", 1)], json!([]))));
    assert!(page.waiting);
    assert_eq!(page.rounds.len(), 1);
    assert_eq!(page.screen, Screen::Playing);
    page.on_event(LaneEvent::Ended {
        session: 2,
        why: EndReason::Asked,
        closing: ok("closed"),
    });
    assert!(page.running());
}

#[test]
fn a_number_search_starts_with_exact_n_and_a_bad_number_is_refused() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(1);
    set_up(&mut page, 1);
    page.act(Action::LookFor(LookingFor::Number));
    page.act(Action::SetNumber("70000".into()));
    assert_eq!(page.act(Action::FirstSnapshot), None);
    assert!(page.error.is_some());
    page.act(Action::SetNumber(" 3 ".into()));
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u8 exact 3")))
    );
}

#[test]
fn the_end_says_what_happened_and_keeps_a_kept_folder_visible() {
    let mut page = playing();
    page.on_event(LaneEvent::Ended {
        session: 3,
        why: EndReason::ChildExited,
        closing: Reply {
            text: "RetroArch could not be confirmed stopped; scratch kept in /s/session-1".into(),
            json: json!({"event": "closed", "scratch_removed": false}),
        },
    });
    let Screen::Closed {
        notice, scratch, ..
    } = &page.screen
    else {
        panic!("{:?}", page.screen);
    };
    assert_eq!(*scratch, Scratch::Kept);
    assert!(
        notice.starts_with("The game window was closed."),
        "{notice}"
    );
    assert!(notice.contains("/s/session-1"), "{notice}");
    assert!(!page.running());
}

#[test]
fn a_failed_start_shows_why_and_the_closing_note() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(4);
    page.on_event(LaneEvent::StartFailed {
        session: 4,
        failure: StartFailure {
            reason: "The core could not be loaded.".into(),
            closing: Some(ok("Scratch data discarded.")),
            diagnostics: None,
            kept_log: None,
        },
    });
    let Screen::Closed { notice, .. } = &page.screen else {
        panic!("{:?}", page.screen);
    };
    assert!(notice.contains("could not be loaded") && notice.contains("discarded"));
}

/// Practical acceptance 2026-11-26: the GUI kept none of RetroArch's
/// output. A failed start shows it under Advanced details (selectable
/// text) and says where it was kept on disk.
#[test]
fn a_failed_start_shows_retroarchs_output_and_where_it_was_kept() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(4);
    page.on_event(LaneEvent::StartFailed {
        session: 4,
        failure: StartFailure {
            reason: "RetroArch did not set up a finder session: it crashed.".into(),
            closing: Some(ok(
                "Scratch data was discarded. RetroArch's output was kept in /k/session-1.log.",
            )),
            diagnostics: Some("--- RetroArch standard error (last lines):\nGameMode ERROR".into()),
            kept_log: Some(Box::new(Ok(PathBuf::from("/k/session-1.log")))),
        },
    });
    let details = page.details.as_deref().unwrap_or_default();
    assert!(
        details.starts_with("What RetroArch reported before it stopped:")
            && details.contains("GameMode ERROR"),
        "{details}"
    );
    let Screen::Closed { notice, .. } = &page.screen else {
        panic!("{:?}", page.screen);
    };
    assert!(notice.contains("kept in /k/session-1.log"), "{notice}");
    // Start again forgets the old output.
    page.act(Action::StartAgain);
    assert!(page.details.is_none());
}

#[test]
fn probe_only_reports_and_closes_at_once() {
    let mut page = FinderPage::new(9, Availability::for_launch(&core("puae"), &[]));
    let Some(Effect::Start { mode, .. }) = page.act(Action::Start) else {
        panic!("probe start");
    };
    assert_eq!(mode, Mode::Probe);
    page.started_as(1);
    let follow = page.on_event(LaneEvent::Started {
        session: 1,
        reply: ok("memory: 512 KiB chip RAM"),
        owned: Vec::new(),
    });
    assert_eq!(follow, Some(Effect::Close));
    assert!(matches!(page.screen, Screen::Probed(_)));
}

#[test]
fn stop_is_always_possible_while_the_game_runs() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    assert!(page.waiting);
    // Even with a request out, Stop goes through.
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
    // Before a start there is nothing to stop.
    assert_eq!(spectrum_page().act(Action::Close), None);
}

#[test]
fn thousands_groups_digits() {
    assert_eq!(thousands(6), "6");
    assert_eq!(thousands(48_769), "48,769");
    assert_eq!(thousands(1_234_567), "1,234,567");
}

fn ended(session: u64, removed: bool) -> LaneEvent {
    LaneEvent::Ended {
        session,
        why: EndReason::Asked,
        closing: Reply {
            text: "closed".into(),
            json: json!({"event": "closed", "scratch_removed": removed}),
        },
    }
}

#[test]
fn stop_while_starting_ignores_the_late_start() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(1);
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
    let late = page.on_event(LaneEvent::Started {
        session: 1,
        reply: ok("started"),
        owned: Vec::new(),
    });
    assert_eq!(late, None);
    assert_eq!(page.screen, Screen::Starting);
    assert!(page.closing && page.waiting);
    // Nothing can be sent while it closes.
    assert_eq!(page.act(Action::FirstSnapshot), None);
    page.on_event(ended(1, true));
    assert!(matches!(
        page.screen,
        Screen::Closed {
            scratch: Scratch::Removed,
            ..
        }
    ));
}

#[test]
fn stop_with_an_answer_on_its_way_never_brings_a_button_back() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(3);
    set_up(&mut page, 3);
    page.act(Action::FirstSnapshot);
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
    // The snapshot's answer arrives: no play follow-up, same screen.
    let follow = page.on_event(answer(
        3,
        scan(0, 48_769, &[("start u8 unknown", 48_769)], json!([])),
    ));
    assert_eq!(follow, None);
    assert_eq!(page.screen, Screen::Setup);
    assert!(page.waiting && page.rounds.is_empty());
    // A refusal from the slot while closing changes nothing either.
    page.refused("The game is closing.");
    assert!(page.closing && page.waiting && page.error.is_none());
    page.on_event(ended(3, false));
    assert!(matches!(
        page.screen,
        Screen::Closed {
            scratch: Scratch::Kept,
            ..
        }
    ));
    assert!(!page.closing && !page.waiting);
}

#[test]
fn a_failed_start_says_removed_only_when_the_engine_said_so() {
    let failed = |closing: Option<Reply>| {
        let mut page = spectrum_page();
        page.act(Action::Start);
        page.started_as(4);
        page.on_event(LaneEvent::StartFailed {
            session: 4,
            failure: StartFailure {
                reason: "no".into(),
                closing,
                diagnostics: None,
                kept_log: None,
            },
        });
        match page.screen {
            Screen::Closed { scratch, .. } => scratch,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(failed(None), Scratch::NothingStarted);
    let with = |json| {
        Some(Reply {
            text: "x".into(),
            json,
        })
    };
    assert_eq!(
        failed(with(json!({"event": "closed", "scratch_removed": true}))),
        Scratch::Removed
    );
    assert_eq!(
        failed(with(json!({"event": "closed", "scratch_removed": false}))),
        Scratch::Kept
    );
    // No word from the engine is never read as removed.
    assert_eq!(failed(with(json!({"event": "closed"}))), Scratch::Kept);
}

#[test]
fn the_probe_report_stays_after_the_probe_closes() {
    let mut page = FinderPage::new(9, Availability::for_launch(&core("puae"), &[]));
    page.act(Action::Start);
    page.started_as(1);
    page.on_event(LaneEvent::Started {
        session: 1,
        reply: ok("memory: 512 KiB chip RAM"),
        owned: Vec::new(),
    });
    page.on_event(ended(1, true));
    let Screen::Closed { probe, .. } = &page.screen else {
        panic!("{:?}", page.screen);
    };
    assert_eq!(probe.as_deref(), Some("memory: 512 KiB chip RAM"));
}

#[test]
fn stop_from_elsewhere_puts_a_running_page_in_its_closing_state() {
    let mut page = playing();
    page.stopping();
    assert!(page.closing && page.waiting);
    // A page that is not running is left alone.
    let mut before = spectrum_page();
    before.stopping();
    assert!(!before.closing && !before.waiting);
}

// ---------------- pause and resume (practical acceptance 2026-11-26) ----------------

fn failed(session: u64, why: &str) -> LaneEvent {
    LaneEvent::Answer {
        session,
        request: 1,
        result: Err(why.into()),
    }
}

/// Setup: the game runs after the start, and Pause game / Resume game work
/// there without leaving Setup; the state shown is only what was confirmed.
#[test]
fn setup_pauses_and_resumes_without_leaving_the_screen() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(2);
    set_up(&mut page, 2);
    assert_eq!(page.game_line(), "Game: running");
    // Already running: Resume game does nothing.
    assert_eq!(page.act(Action::ResumeGame), None);
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    assert_eq!(page.game_line(), "Game: pausing…");
    // Not confirmed yet: still the old confirmed state underneath.
    assert_eq!(page.game_state, GameState::Running);
    page.on_event(answer(2, ok("pause")));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_state, GameState::Paused);
    assert_eq!(page.game_line(), "Game: paused by Cheat Finder");
    assert_eq!(page.act(Action::PauseGame), None);
    assert_eq!(
        page.act(Action::ResumeGame),
        Some(Effect::Send(Command::Play))
    );
    assert_eq!(page.game_line(), "Game: resuming…");
    page.on_event(answer(2, ok("play")));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_state, GameState::Running);
    // The first snapshot still works from either state.
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u8 unknown")))
    );
}

/// Playing: Pause game keeps Playing (Pause and answer still goes to the
/// question); Keep playing is unchanged.
#[test]
fn playing_pauses_and_resumes_and_keep_playing_is_unchanged() {
    let mut page = playing();
    assert_eq!(page.game_state, GameState::Running);
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.screen, Screen::Playing);
    assert_eq!(page.game_state, GameState::Paused);
    // Pause and answer from a paused game still asks the question.
    assert_eq!(
        page.act(Action::PauseAndAnswer),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.screen, Screen::Answer);
    // Answer and Result keep it paused: no Pause/Resume there.
    assert_eq!(page.act(Action::ResumeGame), None);
    assert!(
        page.game_line().contains("until you answer"),
        "{}",
        page.game_line()
    );
    page.act(Action::Answer(Answer::WentDown));
    page.on_event(answer(
        3,
        scan(
            1,
            9,
            &[("start u8 unknown", 48_769), ("decreased", 9)],
            json!([]),
        ),
    ));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(page.game_state, GameState::Paused);
    assert_eq!(page.act(Action::ResumeGame), None);
    assert!(
        page.game_line().contains("Keep playing"),
        "{}",
        page.game_line()
    );
    assert_eq!(
        page.act(Action::KeepPlaying),
        Some(Effect::Send(Command::Play))
    );
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.screen, Screen::Playing);
    assert_eq!(page.game_state, GameState::Running);
}

/// One command at a time: nothing else is sent while pause, resume or a
/// snapshot is on its way (Stop still is).
#[test]
fn pause_resume_and_snapshots_never_overlap() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(4);
    // The resume after the start is on its way.
    page.on_event(LaneEvent::Started {
        session: 4,
        reply: ok("started"),
        owned: Vec::new(),
    });
    assert!(page.waiting);
    for action in [Action::PauseGame, Action::ResumeGame, Action::FirstSnapshot] {
        assert_eq!(page.act(action.clone()), None, "{action:?}");
    }
    page.on_event(answer(4, ok("play")));
    page.act(Action::FirstSnapshot);
    assert_eq!(
        page.game_line(),
        "Game: the finder is taking a snapshot (it pauses the game)…"
    );
    for action in [Action::PauseGame, Action::ResumeGame] {
        assert_eq!(page.act(action.clone()), None, "{action:?}");
    }
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
}

/// A failed pause or resume is shown, and the state becomes "not known"
/// (never the state that was asked for); both buttons come back.
#[test]
fn a_failed_command_never_reports_a_game_state() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(5);
    page.on_event(LaneEvent::Started {
        session: 5,
        reply: ok("started"),
        owned: Vec::new(),
    });
    // The automatic resume fails.
    page.on_event(failed(5, "PAUSE_TOGGLE did not resume the game."));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_state, GameState::Unknown);
    assert!(
        page.game_line().starts_with("Game: not known"),
        "{}",
        page.game_line()
    );
    let error = page.error.clone().unwrap_or_default();
    assert!(
        error.contains("did not resume") && error.contains("not known"),
        "{error}"
    );
    // Either may be tried again.
    assert_eq!(
        page.act(Action::ResumeGame),
        Some(Effect::Send(Command::Play))
    );
    page.on_event(failed(5, "no reply"));
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(failed(5, "no reply"));
    assert_eq!(page.game_state, GameState::Unknown);
    assert_eq!(page.screen, Screen::Setup);
}

/// A pause or resume reply that arrives after Stop, or after the session
/// ended, changes nothing and brings no button back.
#[test]
fn late_pause_or_resume_replies_never_revive_the_session() {
    let mut page = playing();
    page.act(Action::PauseGame);
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
    assert_eq!(page.on_event(answer(3, ok("pause"))), None);
    assert_eq!(page.screen, Screen::Playing);
    assert_eq!(page.game_state, GameState::Running);
    assert_eq!(page.game_line(), "Game: closing…");
    page.on_event(ended(3, true));
    assert!(matches!(page.screen, Screen::Closed { .. }));
    // After the end: a late reply (or start) is ignored too.
    assert_eq!(page.on_event(answer(3, ok("play"))), None);
    assert_eq!(
        page.on_event(LaneEvent::Started {
            session: 3,
            reply: ok("started"),
            owned: Vec::new(),
        }),
        None
    );
    assert!(matches!(page.screen, Screen::Closed { .. }));
    assert_eq!(page.act(Action::ResumeGame), None);
    assert_eq!(page.act(Action::PauseGame), None);
}

/// Undo never touches the game, so it never turns "not known" into
/// "paused" (a failed Keep playing, then Undo).
#[test]
fn undo_after_a_failed_resume_never_claims_paused() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    page.on_event(answer(3, ok("pause")));
    page.act(Action::Answer(Answer::WentDown));
    page.on_event(answer(
        3,
        scan(
            1,
            9,
            &[("start u8 unknown", 48_769), ("decreased", 9)],
            json!([]),
        ),
    ));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(
        page.act(Action::KeepPlaying),
        Some(Effect::Send(Command::Play))
    );
    page.on_event(failed(3, "PAUSE_TOGGLE did not resume the game."));
    assert_eq!(page.game_state, GameState::Unknown);
    assert_eq!(page.act(Action::Undo), Some(Effect::Send(Command::Undo)));
    page.on_event(answer(
        3,
        scan(0, 48_769, &[("start u8 unknown", 48_769)], json!([])),
    ));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(page.game_state, GameState::Unknown);
    assert!(
        page.game_line().starts_with("Game: not known"),
        "{}",
        page.game_line()
    );
}

/// A refused Pause game / Resume game leaves nothing behind: the next
/// "Pause and answer" still opens the question.
#[test]
fn a_refused_toggle_does_not_change_the_next_pause_and_answer() {
    let mut page = playing();
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    page.refused("The finder is busy.");
    assert_eq!(
        page.act(Action::PauseAndAnswer),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.screen, Screen::Answer);
}

#[test]
fn scroll_lock_is_optional_troubleshooting_never_a_setup_step() {
    // Owner (G4 2026-11-26): sessions use Game Focus "detect"; Scroll Lock is
    // offered only when keys are missing, and its costs are stated.
    assert!(
        GAME_FOCUS_HINT.starts_with("If the game ignores some keys, you can press Scroll Lock")
    );
    assert!(GAME_FOCUS_HINT.contains("holds the mouse"));
    assert!(GAME_FOCUS_HINT.contains("Press Scroll Lock again to turn it off"));
    assert!(!GAME_FOCUS_HINT.contains("so all keys reach the game"));
    for step in SETUP_STEPS {
        assert!(
            !step.contains("Scroll Lock") && !step.contains("Game Focus"),
            "{step}"
        );
        assert!(!step.contains("RetroArch's"), "{step}");
    }
}

#[test]
fn a_game_boy_number_above_255_asks_for_the_byte_order_and_then_starts() {
    let new_page = || {
        let mut page = FinderPage::new(7, Availability::for_launch(&core("gambatte"), &[]));
        assert!(matches!(
            page.act(Action::Start),
            Some(Effect::Start { .. })
        ));
        page.started_as(3);
        set_up(&mut page, 3);
        page.act(Action::LookFor(LookingFor::Number));
        page
    };
    // One byte has no order: nothing is asked.
    let mut page = new_page();
    page.act(Action::SetNumber("255".into()));
    assert!(!page.needs_order());
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u8 exact 255")))
    );
    for (order, line) in [
        (NumberOrder::Little, "order little"),
        (NumberOrder::Big, "order big"),
    ] {
        let mut page = new_page();
        page.act(Action::SetNumber("256".into()));
        assert!(page.needs_order());
        // Never assumed: without a choice nothing is sent.
        assert_eq!(page.act(Action::FirstSnapshot), None);
        assert!(page.error.as_deref().unwrap().contains("how the number"));
        assert!(!page.waiting);
        page.act(Action::SetOrder(order));
        assert_eq!(
            page.act(Action::FirstSnapshot),
            Some(Effect::Send(cmd(line)))
        );
        // One request at a time: the start waits for the order's reply.
        assert_eq!(page.act(Action::FirstSnapshot), None);
        assert_eq!(
            page.on_event(answer(3, ok("order"))),
            Some(Effect::Send(cmd("start u16 exact 256")))
        );
        assert!(page.waiting);
        let follow = page.on_event(answer(
            3,
            scan(0, 9, &[("start u16 exact 256", 9)], json!([])),
        ));
        assert_eq!(follow, Some(Effect::Send(Command::Play)));
        page.on_event(answer(3, ok("play")));
        assert_eq!(page.screen, Screen::Playing);
    }
    // A refused order starts nothing.
    let mut page = new_page();
    page.act(Action::SetNumber("300".into()));
    page.act(Action::SetOrder(NumberOrder::Big));
    page.act(Action::FirstSnapshot);
    let follow = page.on_event(LaneEvent::Answer {
        session: 3,
        request: 1,
        result: Err("no".into()),
    });
    assert_eq!(follow, None);
    assert_eq!(page.screen, Screen::Setup);
    // The Spectrum's order is measured: nothing is asked.
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(1);
    set_up(&mut page, 1);
    page.act(Action::LookFor(LookingFor::Number));
    page.act(Action::SetNumber("65535".into()));
    assert!(!page.needs_order());
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u16 exact 65535")))
    );
}
