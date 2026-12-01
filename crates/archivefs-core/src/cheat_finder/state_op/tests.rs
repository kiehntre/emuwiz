use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::time::Duration;

use super::*;
use crate::cheat_finder::retroarch_stdin::link::BoundedPipe;
use crate::cheat_finder::write::{BATCH_TEXT_LIMIT, TEST_PROFILE};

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

fn fact(may_differ: bool) -> MachineFact {
    MachineFact {
        address: 0x5cb4,
        bytes: vec![0xff, 0xff],
        may_differ,
        what: "memory size",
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
    let (id, c, f) = (identity(), canary(), fact(false));
    let b = Bound {
        profile_id: TEST_PROFILE,
        identity: &id,
        canary: &c,
        fact: &f,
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
    let (id, c, f) = (identity(), canary(), fact(false));
    let b = Bound {
        profile_id: TEST_PROFILE,
        identity: &id,
        canary: &c,
        fact: &f,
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
    let set = verification_set(ram, &before, &after, &[0x4010, 0x4011].into()).unwrap();
    assert_eq!(set.len(), MAX_CHECK_BYTES);
    assert_eq!(
        &set[..2],
        &[(0x4010, 9), (0x4011, 0)],
        "edits first, as they are now"
    );
    assert!(set[2..].iter().all(|&(a, v)| (a - base) % 2 == 0 && v == 1));
    // Spread over the whole range, not the first 30.
    assert!(set.last().unwrap().0 > base + 0xc0, "{set:x?}");
    // Too little live state: no set (nothing would prove a restore).
    let mut quiet = before.clone();
    quiet[5] = 1;
    assert_eq!(
        verification_set(ram, &before, &quiet, &[0x4010].into()),
        Err(TooQuiet)
    );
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

fn spectrum() -> RamMap {
    RamMap(crate::cheat_finder::write::write_allowlist(
        "spectrum-48k-fuse",
    ))
}

/// `n` edited bytes: pairs at both sides of each region's edge, the lowest
/// and the highest place, then the rest at 0x8000 and above.
fn edits(n: usize) -> BTreeSet<u32> {
    let mut e: BTreeSet<u32> = [
        0x4000, 0x7ffe, 0x7fff, 0x8000, 0x8001, 0xbffe, 0xbfff, 0xc000, 0xc001, 0xfffe, 0xffff,
    ]
    .into();
    let mut a = 0x9001;
    while e.len() < n {
        e.insert(a);
        a += 0x61;
    }
    assert_eq!(e.len(), n);
    e
}

/// A saved memory (every place the running sample saw change is live) and
/// the set for `n` edits in it.
fn saved_with(n: usize) -> (Vec<u8>, BTreeSet<u32>, Vec<(u32, u8)>) {
    let ram = spectrum();
    let before: Vec<u8> = vec![0; ram.len()];
    let mut after = before.clone();
    for i in (0..after.len()).step_by(0x35) {
        after[i] = 3;
    }
    let e = edits(n);
    for a in &e {
        after[ram.index(*a).unwrap()] = 9;
    }
    let all = edited_bytes(ram, e.iter().copied()).unwrap();
    let set = verification_set(ram, &before, &after, &all).unwrap();
    (after, e, set)
}

/// The finder restores; RetroArch holds `memory` afterwards.
fn restore(set: &[(u32, u8)], memory: &[u8]) -> (Result<(), StateFailure>, String) {
    let mut out = format!("{PRE}LOAD_STATE_SLOT 0{PAUSED}{PAUSED}READ_CORE_MEMORY 0 F3 AF 11 FF\n");
    for (a, _) in set {
        let v = memory[spectrum().index(*a).unwrap()];
        out.push_str(&format!("READ_CORE_MEMORY {a:x} {v:02X}\n"));
    }
    out.push_str(PAUSED);
    let (mut l, stdin, _out) = link(&out);
    let (id, c, f) = (identity(), canary(), fact(false));
    let b = Bound {
        profile_id: TEST_PROFILE,
        identity: &id,
        canary: &c,
        fact: &f,
    };
    let r = load_state(&mut l, &b, set, Duration::from_millis(500));
    (r, sent(l, stdin))
}

#[test]
fn every_edited_byte_is_checked_however_many_there_are() {
    // 17 and 33: just past the two old limits.
    for n in [16, 17, 20, 32, 33, 40, 100, MAX_EDITED_BYTES] {
        let (_, e, set) = saved_with(n);
        let left_out: Vec<u32> = e
            .iter()
            .copied()
            .filter(|e| !set.iter().any(|(a, v)| a == e && *v == 9))
            .collect();
        assert!(left_out.is_empty(), "{n} edits, not checked: {left_out:x?}");
        let live = set.iter().filter(|(a, _)| !e.contains(a)).count();
        assert!(live >= LIVE_BYTES, "{n} edits: {live} live bytes");
        assert_eq!(set.len(), n + live);
        let mut places: Vec<u32> = set.iter().map(|(a, _)| *a).collect();
        places.sort_unstable();
        places.dedup();
        assert_eq!(places.len(), set.len(), "no place twice");
    }
}

#[test]
fn a_wrong_restore_at_any_edited_place_is_detected() {
    for n in [17, 33, MAX_EDITED_BYTES] {
        let (memory, e, set) = saved_with(n);
        let (r, _) = restore(&set, &memory);
        assert_eq!(r, Ok(()), "{n} edits, restored right");
        for wrong in e.iter().copied() {
            let mut memory = memory.clone();
            memory[spectrum().index(wrong).unwrap()] = 8;
            match restore(&set, &memory).0 {
                Err(StateFailure::Serious { reason, .. }) => assert!(
                    reason.contains(&format!("{wrong:#06x} does not hold")),
                    "{reason}"
                ),
                other => panic!("{n} edits, {wrong:#06x} wrong: {other:?}"),
            }
        }
    }
}

#[test]
fn more_edits_than_one_read_back_can_hold_are_refused_not_cut() {
    let ram = spectrum();
    let most = edits(MAX_EDITED_BYTES);
    assert_eq!(edited_bytes(ram, most.iter().copied()).unwrap(), most);
    let over = edits(MAX_EDITED_BYTES + 1);
    let why = edited_bytes(ram, over.iter().copied()).unwrap_err();
    assert!(why.contains("145") && why.contains("144"), "{why}");
    // A place outside the checked memory cannot be checked: refused too.
    for a in [0x3fff, 0x1_0000] {
        let why = edited_bytes(ram, [0x85cc, a]).unwrap_err();
        assert!(why.contains(&format!("{a:#06x}")), "{why}");
    }
    // The largest set fits the one write that confirms a restore.
    let (memory, _, set) = saved_with(MAX_EDITED_BYTES);
    let (r, text) = restore(&set, &memory);
    assert_eq!(r, Ok(()));
    let read_back = &text[text.find("LOAD_STATE_SLOT 0\nGET_STATUS\n").unwrap() + 29..];
    assert!(
        read_back.len() < BATCH_TEXT_LIMIT - 32,
        "{}",
        read_back.len()
    );
    // A set that does not fit is refused before anything is loaded.
    let large: Vec<(u32, u8)> = (0xc000..0xc000 + 200).map(|a| (a, 0)).collect();
    let (r, text) = restore(&large, &memory);
    assert!(matches!(r, Err(StateFailure::Refused(_))), "{r:?}");
    assert_eq!(text, "", "nothing sent");
}

#[test]
fn the_set_is_read_in_few_reads_that_cover_all_of_it() {
    let ram = spectrum();
    let (_, _, set) = saved_with(MAX_EDITED_BYTES);
    let reads = set_reads(ram, &set, 1024);
    assert!(reads.len() <= 48, "{}", reads.len());
    for (a, _) in &set {
        assert!(
            reads.iter().any(|&(s, n)| (s..s + n as u32).contains(a)),
            "{a:#06x}"
        );
    }
    for &(s, n) in &reads {
        assert_eq!(s & 0xc000, (s + n as u32 - 1) & 0xc000, "crosses no region");
    }
}
