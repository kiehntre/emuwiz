use std::io::{Read, Write};
use std::time::Duration;

use super::*;
use crate::cheat_finder::retroarch_stdin::link::BoundedPipe;
use crate::cheat_finder::write::{TEST_PROFILE, Value, WriteKind};

const SESSION: &str = "session-0123456789abcdef";
const PAUSED: &str = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n";
const CANARY: &str = "READ_CORE_MEMORY 0 F3 AF 11 FF\n";

struct SameCore;
impl CoreCheck for SameCore {
    fn core_unchanged(&self) -> bool {
        true
    }
    fn core_hash_unchanged(&self) -> bool {
        true
    }
    fn options_unchanged(&self) -> bool {
        true
    }
}

fn inputs<'a>(profile_id: &'a str, core: &'a SameCore) -> GateInputs<'a> {
    GateInputs {
        session: SESSION,
        state: SessionState::Active,
        profile_id,
        core: Some(core),
        byte_order: Some(Order::Little),
        active: &[],
        pause_confirmed: true,
    }
}

fn request() -> WriteRequest {
    WriteRequest {
        session: SESSION.into(),
        address: 0x5c78,
        value: Value::U8(3),
        kind: WriteKind::SetOnce,
    }
}

fn identity() -> SessionIdentity {
    SessionIdentity {
        session: SESSION.into(),
        system: "zx_spectrum".into(),
        basename: "meteor".into(),
        crc32: 0x5f82_7fbc,
    }
}

fn canary() -> Canary {
    Canary {
        address: 0,
        bytes: vec![0xf3, 0xaf, 0x11, 0xff],
    }
}

/// A bounded link whose stdout holds `output`, and RetroArch's stdin end.
fn link(output: &str) -> (Link, std::io::PipeReader, std::io::PipeWriter) {
    let (stdin_r, stdin_w) = std::io::pipe().unwrap();
    let (out_r, mut out_w) = std::io::pipe().unwrap();
    out_w.write_all(output.as_bytes()).unwrap();
    let l = Link::new_bounded(BoundedPipe::new(stdin_w, BATCH_TIMEOUT), out_r);
    (l, stdin_r, out_w)
}

fn replies(back: &str) -> String {
    format!(
        "{PAUSED}{CANARY}READ_CORE_MEMORY 5c78 07\nWRITE_CORE_MEMORY 5c78 1\n\
         READ_CORE_MEMORY 5c78 {back}\n{PAUSED}"
    )
}

fn nothing_sent(l: Link, mut stdin: std::io::PipeReader) {
    drop(l);
    let mut rest = Vec::new();
    stdin.read_to_end(&mut rest).unwrap();
    assert!(
        rest.is_empty(),
        "sent: {:?}",
        String::from_utf8_lossy(&rest)
    );
}

fn run(l: &mut Link, lock: &mut WriteLock, profile: &str) -> WriteOutcome {
    let core = SameCore;
    write_once(
        l,
        lock,
        &inputs(profile, &core),
        &request(),
        identity(),
        canary(),
        Duration::from_secs(2),
    )
}

#[test]
fn a_good_write_is_sent_once_and_verified() {
    let (mut l, mut stdin, _out) = link(&replies("03"));
    let mut lock = WriteLock::Open;
    let WriteOutcome::Written(ok) = run(&mut l, &mut lock, TEST_PROFILE) else {
        panic!("not written");
    };
    assert_eq!(ok.before, vec![7]);
    assert!(lock.is_open());
    let mut sent = vec![0; 6];
    stdin.read_exact(&mut sent).unwrap();
    assert_eq!(&sent, b"GET_ST");
}

#[test]
fn every_other_profile_and_a_wrong_canary_are_refused_and_nothing_is_sent() {
    // spectrum-48k-fuse: the test canary is not its measured one.
    for profile in [
        "spectrum-48k-fuse",
        "spectrum-128k-fuse",
        "game-boy-gambatte",
        "nes-fceumm",
    ] {
        let (mut l, stdin, _out) = link(&replies("03"));
        let mut lock = WriteLock::Open;
        assert!(
            matches!(run(&mut l, &mut lock, profile), WriteOutcome::Refused(_)),
            "{profile}"
        );
        assert!(lock.is_open());
        nothing_sent(l, stdin);
    }
}

#[test]
fn an_unbounded_link_or_a_gate_refusal_sends_nothing() {
    // 83a: not bounded.
    let (stdin_r, stdin_w) = std::io::pipe().unwrap();
    let (out_r, mut out_w) = std::io::pipe().unwrap();
    out_w.write_all(replies("03").as_bytes()).unwrap();
    let mut l = Link::new(stdin_w, out_r);
    let mut lock = WriteLock::Open;
    let WriteOutcome::Refused(r) = run(&mut l, &mut lock, TEST_PROFILE) else {
        panic!("not refused");
    };
    assert!(r.0.contains("bounded"), "{r:?}");
    assert!(lock.is_open());
    nothing_sent(l, stdin_r);
    // The gate: another session's request.
    let (mut l, stdin, _out) = link(&replies("03"));
    let core = SameCore;
    let mut other = request();
    other.session = "session-ffffffffffffffff".into();
    let out = write_once(
        &mut l,
        &mut lock,
        &inputs(TEST_PROFILE, &core),
        &other,
        identity(),
        canary(),
        Duration::from_secs(2),
    );
    assert!(matches!(out, WriteOutcome::Refused(_)));
    nothing_sent(l, stdin);
}

#[test]
fn a_wrong_read_back_closes_the_lock_and_keeps_the_evidence() {
    let (mut l, _stdin, _out) = link(&replies("00"));
    let mut lock = WriteLock::Open;
    let WriteOutcome::Failed { failure, evidence } = run(&mut l, &mut lock, TEST_PROFILE) else {
        panic!("not failed");
    };
    assert!(failure.reason.contains("read-back"), "{failure:?}");
    assert!(!lock.is_open());
    assert!(evidence.replies.contains("READ_CORE_MEMORY 5c78 00"));
    assert_eq!(evidence.profile_id, TEST_PROFILE);
    // Nothing more is written in this session.
    let (mut l2, stdin2, _out2) = link(&replies("03"));
    assert!(matches!(
        run(&mut l2, &mut lock, TEST_PROFILE),
        WriteOutcome::Refused(_)
    ));
    nothing_sent(l2, stdin2);
}

#[test]
fn a_batch_cut_short_closes_the_lock_and_breaks_the_link() {
    // Only the first three replies arrive (a partial batch).
    let (mut l, _stdin, _out) = link(&format!("{PAUSED}{CANARY}READ_CORE_MEMORY 5c78 07\n"));
    let mut lock = WriteLock::Open;
    let core = SameCore;
    let out = write_once(
        &mut l,
        &mut lock,
        &inputs(TEST_PROFILE, &core),
        &request(),
        identity(),
        canary(),
        Duration::from_millis(200),
    );
    let WriteOutcome::Failed { failure, evidence } = out else {
        panic!("not failed");
    };
    assert!(failure.reason.contains("did not complete"), "{failure:?}");
    assert!(!lock.is_open());
    assert!(l.broken().is_some());
    assert_eq!(evidence.replies.lines().count(), 3);
    // A broken link refuses before the gate is even asked.
    let mut open = WriteLock::Open;
    assert!(matches!(
        run(&mut l, &mut open, TEST_PROFILE),
        WriteOutcome::Refused(_)
    ));
}
