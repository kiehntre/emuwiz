use std::io::{Read, Write};
use std::time::Duration;

use super::*;
use crate::cheat_finder::retroarch_stdin::link::BoundedPipe;
use crate::cheat_finder::write::TEST_PROFILE;

const SESSION: &str = "session-0123456789abcdef";
/// The identity check's replies (as before every write).
const PRE: &str = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n\
                   READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 5cb4 FF FF\n";
const PAUSED: &str = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n";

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

fn link(output: &str) -> (Link, std::io::PipeReader, std::io::PipeWriter) {
    let (stdin_r, stdin_w) = std::io::pipe().unwrap();
    let (out_r, mut out_w) = std::io::pipe().unwrap();
    out_w.write_all(output.as_bytes()).unwrap();
    let l = Link::new_bounded(BoundedPipe::new(stdin_w, BATCH_TIMEOUT), out_r);
    (l, stdin_r, out_w)
}

fn sent(l: Link, mut stdin: std::io::PipeReader) -> String {
    drop(l);
    let mut rest = Vec::new();
    stdin.read_to_end(&mut rest).unwrap();
    String::from_utf8(rest).unwrap()
}

fn set() -> Vec<(u32, u8)> {
    vec![(0x85cc, 6), (0x8000, 0x12), (0x5c78, 0x40)]
}

/// The load reply as RetroArch 1.21.0 writes it (no newline), the status
/// behind it, then the read-back exchange.
fn load_replies(status_after_load: &str, values: [&str; 3]) -> String {
    format!(
        "{PRE}LOAD_STATE_SLOT 0{status_after_load}{PAUSED}READ_CORE_MEMORY 0 F3 AF 11 FF\n\
         READ_CORE_MEMORY 85cc {}\nREAD_CORE_MEMORY 8000 {}\nREAD_CORE_MEMORY 5c78 {}\n{PAUSED}",
        values[0], values[1], values[2]
    )
}

fn load(output: &str) -> (Result<(), StateFailure>, String) {
    let (mut l, stdin, _out) = link(output);
    let (id, c) = (identity(), canary());
    let b = Bound {
        profile_id: TEST_PROFILE,
        identity: &id,
        canary: &c,
        machine_from_content: false,
    };
    let r = load_state(&mut l, &b, &set(), Duration::from_millis(500));
    (r, sent(l, stdin))
}

#[test]
fn a_restore_is_confirmed_only_by_the_whole_set_read_back_with_the_canary() {
    let (r, text) = load(&load_replies(PAUSED, ["06", "12", "40"]));
    assert_eq!(r, Ok(()));
    assert_eq!(
        text,
        "GET_STATUS\nREAD_CORE_MEMORY 0 4\nREAD_CORE_MEMORY 5cb4 2\n\
         LOAD_STATE_SLOT 0\nGET_STATUS\n\
         GET_STATUS\nREAD_CORE_MEMORY 0 4\nREAD_CORE_MEMORY 85cc 1\nREAD_CORE_MEMORY 8000 1\n\
         READ_CORE_MEMORY 5c78 1\nGET_STATUS\n",
        "identity check, the load with its status, then one read-back write"
    );
}

#[test]
fn anything_not_as_saved_is_a_serious_failure() {
    let playing = "GET_STATUS PLAYING zx_spectrum,meteor,crc32=5f827fbc\n";
    let other = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbd\n";
    for (out, why) in [
        (
            load_replies(PAUSED, ["06", "13", "40"]),
            "0x8000 does not hold",
        ),
        (load_replies(playing, ["06", "12", "40"]), "not paused"),
        (load_replies(other, ["06", "12", "40"]), "not the bound one"),
        (
            load_replies(PAUSED, ["06", "12", "40"])
                .replace("LOAD_STATE_SLOT 0", "LOAD_STATE_SLOT 7"),
            "slot 7",
        ),
        (
            load_replies(PAUSED, ["06", "12", "40"]).replace(
                "READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 85cc",
                "READ_CORE_MEMORY 0 F3 AF 11 FE\nREAD_CORE_MEMORY 85cc",
            ),
            "machine check",
        ),
    ] {
        let (r, _) = load(&out);
        match r {
            Err(StateFailure::Serious { reason, .. }) => {
                assert!(reason.contains(why), "{why}: {reason}")
            }
            other => panic!("{why}: {other:?}"),
        }
    }
    // A failed identity check sends no load at all.
    let (r, text) =
        load(&load_replies(PAUSED, ["06", "12", "40"]).replacen("PAUSED", "PLAYING", 1));
    assert!(matches!(r, Err(StateFailure::Serious { .. })), "{r:?}");
    assert!(!text.contains("LOAD_STATE_SLOT"), "{text}");
}

#[test]
fn a_save_is_confirmed_by_a_new_settled_file_at_the_exact_slot_path() {
    let d = tempfile::tempdir().unwrap();
    let content = d.path().join("content").join("Jet Set Willy [cr].z80");
    let path = slot_path(&content).unwrap();
    assert_eq!(
        path,
        d.path().join("states").join("Jet Set Willy [cr].state")
    );
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let (id, c) = (identity(), canary());
    let b = Bound {
        profile_id: TEST_PROFILE,
        identity: &id,
        canary: &c,
        machine_from_content: false,
    };
    // RetroArch writes the file a little after SAVE_STATE.
    let p2 = path.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        fs::write(&p2, b"state bytes").unwrap();
    });
    let (mut l, stdin, _out) = link(PRE);
    let f = save_state(&mut l, &b, &path, Duration::from_millis(500)).unwrap();
    writer.join().unwrap();
    assert_eq!(f.len, 11);
    assert_eq!(f.sha256, hash_file(&path).unwrap());
    assert!(sent(l, stdin).ends_with("SAVE_STATE\n"));
    // No new file (the old one is not taken for a new save): refused,
    // nothing else sent.
    let (mut l, stdin, _out) = link(PRE);
    let r = save_state(&mut l, &b, &path, Duration::from_millis(500));
    assert!(
        matches!(&r, Err(StateFailure::Refused(why)) if why.contains("did not save")),
        "{r:?}"
    );
    assert!(sent(l, stdin).ends_with("SAVE_STATE\n"));
    // A link at the slot path is never used.
    let link_path = d.path().join("states").join("linked.state");
    std::os::unix::fs::symlink(&path, &link_path).unwrap();
    let (mut l, _stdin, _out) = link(PRE);
    let r = save_state(&mut l, &b, &link_path, Duration::from_millis(500));
    assert!(matches!(r, Err(StateFailure::Refused(_))), "{r:?}");
}

#[test]
fn the_verification_set_puts_edits_first_spreads_live_bytes_and_needs_enough() {
    const PAGE: [Span; 1] = [Span {
        start: 0x4000,
        end: 0x4100,
    }];
    let (ram, base) = (RamMap(&PAGE), 0x4000);
    let before = vec![0u8; 0x100];
    let mut after = before.clone();
    for i in (0..0x100).step_by(2) {
        after[i] = 1;
    }
    after[0x10] = 9;
    let set = verification_set(ram, &before, &after, &[0x4010, 0x4011]).unwrap();
    assert_eq!(set.len(), MAX_CHECK_BYTES);
    assert_eq!(
        &set[..2],
        &[(0x4010, 9), (0x4011, 0)],
        "edits first, as they are now"
    );
    assert!(set[2..].iter().all(|&(a, v)| (a - base) % 2 == 0 && v == 1));
    // Spread over the whole range, not the first 30.
    assert!(set.last().unwrap().0 > base + 0xc0, "{set:x?}");
    // Many edits: all are checked, with room kept for live bytes.
    let many: Vec<u32> = (0x4000..0x4018).collect();
    let set = verification_set(ram, &before, &after, &many).unwrap();
    assert_eq!(set.len(), MAX_CHECK_BYTES);
    assert!(many.iter().all(|e| set.iter().any(|(a, _)| a == e)));
    // Too little live state: no set (nothing would prove a restore).
    let mut quiet = before.clone();
    quiet[5] = 1;
    assert_eq!(verification_set(ram, &before, &quiet, &[0x4010]), None);
}

#[test]
fn regions_that_do_not_touch_are_read_and_addressed_by_themselves() {
    const APART: [Span; 2] = [
        Span {
            start: 0x1000,
            end: 0x1003,
        },
        Span {
            start: 0x9000,
            end: 0x9002,
        },
    ];
    let ram = RamMap(&APART);
    assert_eq!(ram.len(), 5);
    assert_eq!(
        ram.reads(2),
        vec![(0x1000, 0, 2), (0x1002, 2, 1), (0x9000, 3, 2)],
        "no read crosses a region's end"
    );
    assert_eq!(ram.index(0x1002), Some(2));
    assert_eq!(ram.index(0x1003), None);
    assert_eq!(ram.index(0x9001), Some(4));
    assert_eq!(
        ram.addresses().collect::<Vec<_>>(),
        vec![0x1000, 0x1001, 0x1002, 0x9000, 0x9001]
    );
}
