use super::super::Pine;
use super::super::fake::Fake;
use super::*;

const TESTED: &str = "f8162e3d6b0ce75f54d0e10605d368b3678fda969bb1e806277500156c85fa10";
const WAIT: Duration = Duration::from_secs(1);
const HEALTH: u32 = 0x0013_3918;

fn rig() -> (tempfile::TempDir, PineWork<Fake>) {
    let tmp = tempfile::tempdir().unwrap();
    let backend = PineBackend::connect(Pine::new(Fake::new()), tmp.path().join("sstates")).unwrap();
    (tmp, PineWork::new(backend, TESTED.into(), true))
}

fn bound() -> (tempfile::TempDir, PineWork<Fake>) {
    let (tmp, mut work) = rig();
    work.write_binding("session-1", PROFILE_ID).unwrap();
    (tmp, work)
}

fn fake(work: &mut PineWork<Fake>) -> &mut Fake {
    &mut work.backend().pine().stream
}

fn set(address: u32, value: Value) -> WriteRequest {
    WriteRequest {
        session: "session-1".into(),
        address,
        value,
        kind: WriteKind::SetOnce,
    }
}

fn once(work: &mut PineWork<Fake>, request: &WriteRequest) -> WriteOutcome {
    work.write_once(
        request,
        SessionState::Active,
        Some(Order::Little),
        &[],
        false,
        WAIT,
    )
}

fn u16le(value: u16) -> Value {
    Value::U16 {
        value,
        order: Order::Little,
    }
}

fn writes_sent(work: &mut PineWork<Fake>) -> usize {
    fake(work)
        .sent
        .iter()
        .filter(|message| message.contains(&0x04) && message.len() > 5)
        .count()
}

#[test]
fn a_change_arrives_is_read_back_and_gives_the_bytes_that_were_there() {
    let (_tmp, mut work) = bound();
    fake(&mut work).ram[HEALTH as usize..HEALTH as usize + 2].copy_from_slice(&[0x10, 0x27]);
    assert!(work.needs_first_write());
    let out = once(&mut work, &set(HEALTH, u16le(500)));
    let WriteOutcome::Written(ok) = out else {
        panic!("{out:?}");
    };
    assert_eq!((ok.before, ok.paused), (vec![0x10, 0x27], false));
    assert_eq!(
        &fake(&mut work).ram[HEALTH as usize..HEALTH as usize + 2],
        &500u16.to_le_bytes()
    );
    assert!(!work.needs_first_write());
    assert!(work.holds_still_by_capture());
    assert_eq!(work.running_identity().as_deref(), Some(TESTED));
}

#[test]
fn nothing_is_written_before_writing_is_bound() {
    let (_tmp, mut work) = rig();
    let out = once(&mut work, &set(HEALTH, Value::U8(1)));
    assert!(matches!(out, WriteOutcome::Refused(_)), "{out:?}");
    assert!(work.hold(HEALTH, Value::U8(1)).is_err());
    assert_eq!(fake(&mut work).ram[HEALTH as usize], 0);
}

#[test]
fn binding_needs_the_pcsx2_profile_the_tested_build_and_the_same_game() {
    let (_tmp, mut work) = rig();
    assert!(work.write_binding("s", "spectrum-48k-fuse").is_err());
    // A failed binding closes writing for good.
    assert!(work.write_binding("s", PROFILE_ID).is_ok());
    let out = work.write_once(
        &WriteRequest {
            session: "s".into(),
            ..set(HEALTH, Value::U8(1))
        },
        SessionState::Active,
        Some(Order::Little),
        &[],
        false,
        WAIT,
    );
    assert!(matches!(out, WriteOutcome::Refused(_)), "{out:?}");

    let tmp = tempfile::tempdir().unwrap();
    let backend = PineBackend::connect(Pine::new(Fake::new()), tmp.path().join("s")).unwrap();
    let mut other_build = PineWork::new(backend, "0".repeat(64), false);
    assert!(
        other_build
            .write_binding("s", PROFILE_ID)
            .unwrap_err()
            .contains("not been checked")
    );

    let (_tmp, mut work) = rig();
    fake(&mut work).serial = "SLUS-20000";
    assert!(work.write_binding("s", PROFILE_ID).is_err());
}

#[test]
fn only_the_games_own_memory_little_endian_and_this_session() {
    let (_tmp, mut work) = bound();
    let refused = |work: &mut PineWork<Fake>, request: WriteRequest| {
        let out = once(work, &request);
        assert!(matches!(out, WriteOutcome::Refused(_)), "{out:?}");
    };
    // The console's kernel area, the very end, and past it.
    refused(&mut work, set(0x0000_1000, Value::U8(1)));
    refused(&mut work, set(0x000f_ffff, u16le(1)));
    refused(&mut work, set(0x01ff_ffff, u16le(1)));
    refused(&mut work, set(0x0200_0000, Value::U8(1)));
    refused(
        &mut work,
        set(
            HEALTH,
            Value::U16 {
                value: 1,
                order: Order::Big,
            },
        ),
    );
    refused(
        &mut work,
        WriteRequest {
            session: "another".into(),
            ..set(HEALTH, Value::U8(1))
        },
    );
    refused(
        &mut work,
        WriteRequest {
            kind: WriteKind::FreezeTick,
            ..set(HEALTH, Value::U8(1))
        },
    );
    // A stopping session writes nothing new; restoring puts originals back only.
    for state in [
        SessionState::Cancelling,
        SessionState::Closing,
        SessionState::Ended,
    ] {
        let out = work.write_once(
            &set(HEALTH, Value::U8(1)),
            state,
            Some(Order::Little),
            &[],
            false,
            WAIT,
        );
        assert!(matches!(out, WriteOutcome::Refused(_)), "{state:?}");
    }
    assert_eq!(
        writes_sent(&mut work),
        0,
        "nothing was sent for any of these"
    );
    let restore = WriteRequest {
        kind: WriteKind::Restore,
        ..set(HEALTH, Value::U8(7))
    };
    let out = work.write_once(
        &restore,
        SessionState::Restoring,
        Some(Order::Little),
        &[],
        false,
        WAIT,
    );
    assert!(matches!(out, WriteOutcome::Written(_)), "{out:?}");
}

#[test]
fn another_game_stops_writing_for_the_session_and_nothing_is_sent() {
    let (_tmp, mut work) = bound();
    fake(&mut work).crc = "00000000";
    let out = once(&mut work, &set(HEALTH, Value::U8(9)));
    assert!(matches!(out, WriteOutcome::NotVerified { .. }), "{out:?}");
    assert_eq!(fake(&mut work).ram[HEALTH as usize], 0);
    // Even when the game is back, the lock stays closed.
    fake(&mut work).crc = "c19a374e";
    let out = once(&mut work, &set(HEALTH, Value::U8(9)));
    assert!(matches!(out, WriteOutcome::Refused(_)), "{out:?}");
    assert_eq!(writes_sent(&mut work), 0);
}

#[test]
fn a_reply_that_is_not_as_expected_stops_writing_and_keeps_evidence() {
    let (_tmp, mut work) = bound();
    assert!(matches!(
        once(&mut work, &set(HEALTH, Value::U8(1))),
        WriteOutcome::Written(_)
    ));
    work.hold(HEALTH, Value::U8(1)).unwrap();
    // PCSX2 answers the change, but the value read back is not the one
    // written.
    fake(&mut work).deaf = true;
    let out = once(&mut work, &set(HEALTH + 8, Value::U8(2)));
    let WriteOutcome::Failed { failure, evidence } = out else {
        panic!("{out:?}");
    };
    assert!(failure.reason.contains("read back"), "{}", failure.reason);
    assert_eq!(evidence.identity.basename, "SCUS-97472");
    assert_eq!(evidence.profile_id, PROFILE_ID);
    assert!(work.held().is_empty(), "nothing is held after a failure");
    fake(&mut work).deaf = false;
    assert!(work.hold(HEALTH, Value::U8(1)).is_err());
    let out = once(&mut work, &set(HEALTH, Value::U8(3)));
    assert!(matches!(out, WriteOutcome::Refused(_)), "{out:?}");
}

#[test]
fn a_connection_that_stops_answering_stops_writing_before_anything_is_sent() {
    let (_tmp, mut work) = bound();
    fake(&mut work).cut = 1;
    let out = once(&mut work, &set(HEALTH, Value::U8(2)));
    // The check before the write is the first thing to fail: nothing was
    // written, and writing is off for the session.
    assert!(matches!(out, WriteOutcome::NotVerified { .. }), "{out:?}");
    fake(&mut work).cut = 0;
    assert_eq!(fake(&mut work).ram[HEALTH as usize], 0);
    let out = once(&mut work, &set(HEALTH, Value::U8(2)));
    assert!(matches!(out, WriteOutcome::Refused(_)), "{out:?}");
}

#[test]
fn held_values_are_written_each_tick_after_one_change_was_seen() {
    let (_tmp, mut work) = bound();
    assert!(
        work.hold(HEALTH, u16le(1000)).is_err(),
        "not before a change was seen to arrive"
    );
    assert!(matches!(
        once(&mut work, &set(HEALTH, u16le(1000))),
        WriteOutcome::Written(_)
    ));
    work.hold(HEALTH, u16le(1000)).unwrap();
    assert!(work.hold(HEALTH + 1, Value::U8(1)).is_err(), "overlapping");
    // The game lowers it; the tick puts it back.
    fake(&mut work).ram[HEALTH as usize..HEALTH as usize + 2].copy_from_slice(&[1, 0]);
    let ticks = work.freeze_tick(WAIT, Some(Order::Little));
    assert_eq!(ticks.len(), 1);
    assert!(matches!(ticks[0].1, WriteOutcome::Written(_)));
    assert_eq!(
        &fake(&mut work).ram[HEALTH as usize..HEALTH as usize + 2],
        &1000u16.to_le_bytes()
    );
    // A set-once over a held place is refused; released, it is not written again.
    let out = once(&mut work, &set(HEALTH, u16le(5)));
    assert!(matches!(out, WriteOutcome::Refused(_)), "{out:?}");
    assert!(work.release(HEALTH).is_some());
    fake(&mut work).ram[HEALTH as usize] = 3;
    assert!(work.freeze_tick(WAIT, Some(Order::Little)).is_empty());
    assert_eq!(fake(&mut work).ram[HEALTH as usize], 3);
    // At most four.
    for i in 0..4 {
        work.hold(HEALTH + 0x100 + 4 * i, Value::U8(1)).unwrap();
    }
    assert!(work.hold(HEALTH + 0x200, Value::U8(1)).is_err());
    assert_eq!(work.release_all(), 4);
}

#[test]
fn closing_writes_is_for_good_and_save_points_are_refused() {
    let (_tmp, mut work) = bound();
    assert!(matches!(
        work.save_state(WAIT),
        Err(StateFailure::Refused(_))
    ));
    assert!(matches!(
        work.load_state(&[], false, WAIT),
        Err(StateFailure::Refused(_))
    ));
    work.close_writes("the person stopped");
    let out = once(&mut work, &set(HEALTH, Value::U8(1)));
    assert!(matches!(out, WriteOutcome::Refused(_)), "{out:?}");
}

#[test]
fn the_compatibility_check_tries_a_capture_and_a_change_and_puts_it_back() {
    let (_tmp, mut work) = rig();
    let path = work.backend().capture_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let memory = vec![0u8; super::super::EE_RAM as usize];
    fake(&mut work).state = Some((path, super::super::fake::state_with(&memory)));
    work.self_check().unwrap();
    assert!(fake(&mut work).ram.iter().all(|b| *b == 0), "put back");

    // A PCSX2 that answers changes without making them does not pass.
    fake(&mut work).deaf = true;
    assert!(work.self_check().unwrap_err().contains("read back"));
    // Nor one whose capture never arrives.
    fake(&mut work).deaf = false;
    fake(&mut work).state = None;
    work.backend()
        .set_wait(std::time::Duration::from_millis(200));
    assert!(work.self_check().unwrap_err().contains("memory capture"));
}
