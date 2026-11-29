//! Structure-only replays of the spike's measured memory maps.
//!
//! The fixtures hold block layouts, timing and counter addresses. All bytes
//! are synthetic; no ROM, BIOS or game memory is stored.

mod common;

use archivefs_memscan::testing::{ReplayBackend, Trace, run_contract, synthetic_byte};
use archivefs_memscan::*;
use common::*;

fn load(name: &str) -> ReplayBackend {
    let path = format!("{}/tests/fixtures/{name}.trace", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap();
    ReplayBackend::new(Trace::parse(&text).unwrap())
}

const ALL: [&str; 4] = ["fuse48", "gambatte-gb", "mgba-gb", "puae-amiga"];

#[test]
fn fixtures_have_the_measured_shape() {
    // (name, regions, total bytes) from the spike's suite2 results.
    let want = [
        ("fuse48", 1, 0x10000),
        ("gambatte-gb", 2, 49_152),
        ("mgba-gb", 4, 49_568),
        ("puae-amiga", 1, 0x80_0000),
    ];
    for (name, regions, total) in want {
        let b = load(name);
        assert_eq!(b.regions().len(), regions, "{name}");
        assert_eq!(b.trace().total_bytes(), total, "{name}");
        // A trace knows address ranges only.
        assert!(
            b.regions()
                .iter()
                .all(|r| r.kind.provenance == Provenance::NotReported)
        );
    }
}

#[test]
fn every_fixture_passes_the_contract() {
    for name in ALL {
        for cap in [REQUEST_CAP_STDIN, REQUEST_CAP_UDP] {
            let mut b = load(name);
            let report = run_contract(&mut b, &ReadOptions { request_cap: cap });
            assert!(report.passed(), "{name} cap {cap}: {:?}", report.failures());
        }
    }
}

#[test]
fn full_snapshot_request_counts_follow_block_layout() {
    // (name, replies with the stdin cap, replies with the UDP cap)
    let want = [
        ("fuse48", 32, 32),
        ("gambatte-gb", 5, 7),
        ("mgba-gb", 9, 11),
        ("puae-amiga", 512, 1024),
    ];
    for (name, stdin, udp) in want {
        for (cap, expected) in [(REQUEST_CAP_STDIN, stdin), (REQUEST_CAP_UDP, udp)] {
            let mut b = load(name);
            b.pause().unwrap();
            let idn = b.identity().unwrap();
            let opts = SnapshotOptions {
                read: ReadOptions { request_cap: cap },
                ..SnapshotOptions::default()
            };
            let s = take_snapshot(&mut b, &idn, None, &opts, &NoProgress, &none()).unwrap();
            assert_eq!(b.reads(), expected, "{name} cap {cap}");
            assert_eq!(s.total_bytes(), b.trace().total_bytes());
        }
    }
}

#[test]
fn block_boundaries_show_as_short_replies() {
    let mut b = load("mgba-gb");
    b.pause().unwrap();
    let s = snap(&mut b);
    // The I/O + HRAM + IE run 0xff00-0x10000 is three blocks: 128, 127, 1.
    let high = s
        .regions()
        .iter()
        .find(|r| r.region().start == 0xff00)
        .unwrap();
    assert_eq!(high.short_reply_ends(), [0xff80, 0xffff]);
    assert_eq!(high.largest_reply(), 128);
    let mut f = load("fuse48");
    f.pause().unwrap();
    let s = snap(&mut f);
    assert_eq!(s.regions()[0].short_reply_ends().len(), 31);
    assert_eq!(s.regions()[0].largest_reply(), 2048);
}

#[test]
fn gaps_between_blocks_are_refused() {
    let mut b = load("gambatte-gb");
    // 0xa000-0xbfff (cartridge RAM) and 0xe000+ are not in gambatte's map.
    assert!(matches!(b.read(0xa000, 1), Err(BackendError::Refused(_))));
    assert!(matches!(b.read(0xfe00, 1), Err(BackendError::Refused(_))));
}

#[test]
fn bytes_are_synthetic() {
    let mut b = load("puae-amiga");
    b.pause().unwrap();
    let reply = b.read(0x1000, 16).unwrap();
    let expect: Vec<u8> = (0x1000..0x1010).map(synthetic_byte).collect();
    assert_eq!(reply.bytes, expect);
}

#[test]
fn paused_timing_matches_the_spike() {
    // suite2 paused full passes: Fuse 534 ms, PUAE 8543 ms.
    for (name, ms) in [("fuse48", 534), ("puae-amiga", 8543)] {
        let mut b = load(name);
        b.pause().unwrap();
        snap(&mut b);
        let got_ms = b.elapsed_us() / 1000;
        assert!(
            got_ms.abs_diff(ms) <= ms / 100,
            "{name}: {got_ms} ms vs {ms} ms"
        );
    }
}

#[test]
fn running_reads_span_frames_paused_reads_do_not() {
    // Spike: a running full pass took ~33 frames on Fuse, ~513 on PUAE.
    for (name, frames) in [("fuse48", 32), ("puae-amiga", 512)] {
        let mut b = load(name);
        let region = b.regions()[0].clone();
        read_range(
            &mut b,
            &region,
            region.start,
            region.len,
            &ReadOptions::default(),
            &NoProgress,
            &none(),
        )
        .unwrap();
        assert_eq!(b.frame(), frames, "{name}");
        b.pause().unwrap();
        snap(&mut b);
        assert_eq!(b.frame(), frames, "{name}: paused snapshot moved the frame");
    }
}

/// Rehearsal of Gate 4 on synthetic bytes: an unknown-value scan plus
/// "increased by 1" over one frame advance isolates Fuse's FRAMES address.
#[test]
fn unknown_value_scan_finds_the_fuse_frame_counter() {
    let mut b = load("fuse48");
    b.pause().unwrap();
    let u16le = ScanSpec {
        byte_order: Some(ByteOrder::Little),
        ..ScanSpec::new(ValueType::U16)
    };
    let s0 = snap(&mut b);
    let mut set = initial_scan(&s0, &u16le, &InitialScan::Unknown, &limits(), &none()).unwrap();
    assert_eq!(set.len(), 0x8000);
    let mut prev = s0;
    for _ in 0..3 {
        b.frame_advance().unwrap();
        let cur = snap(&mut b);
        set = narrow(
            &set,
            &prev,
            &cur,
            &Narrow::IncreasedBy(Value::U16(1)),
            &limits(),
            &none(),
        )
        .unwrap();
        prev = cur;
    }
    assert_eq!(addrs(&set), [0x5c78]);
}

#[test]
fn amiga_counter_is_big_endian_and_needs_the_right_order() {
    let mut b = load("puae-amiga");
    b.pause().unwrap();
    let s0 = snap(&mut b);
    b.frame_advance().unwrap();
    let s1 = snap(&mut b);
    let find = |order| {
        let sp = ScanSpec {
            byte_order: Some(order),
            ..ScanSpec::new(ValueType::U16)
        };
        let all = initial_scan(&s0, &sp, &InitialScan::Unknown, &limits(), &none()).unwrap();
        addrs(
            &narrow(
                &all,
                &s0,
                &s1,
                &Narrow::IncreasedBy(Value::U16(1)),
                &limits(),
                &none(),
            )
            .unwrap(),
        )
    };
    assert_eq!(find(ByteOrder::Big), [0xe8a4]);
    assert!(!find(ByteOrder::Little).contains(&0xe8a4));
}

#[test]
fn trace_parser_rejects_bad_input() {
    let bad = [
        ("", "at least one block"),
        ("block 0x0 0x0", "empty"),
        ("block 0x0 0x10\nblock 0x8 0x10", "overlap"),
        ("block zz 0x10", "not a number"),
        ("bogus 1", "unknown directive"),
        ("identity x nothex\nblock 0 1", "crc32"),
        ("counter 0 3 le\nblock 0 1", "width"),
        ("counter 0 2 middle\nblock 0 1", "order"),
    ];
    for (text, msg) in bad {
        let err = Trace::parse(text).unwrap_err();
        assert!(err.to_string().contains(msg), "{text:?}: {err}");
    }
    let ok = Trace::parse("name a b  # comment\nblock 16 0x10\nblock 0 16\nreply_us 5").unwrap();
    assert_eq!(ok.name, "a b");
    assert_eq!(ok.blocks, [(0, 16), (16, 16)]);
    assert_eq!(ok.regions().len(), 1);
    assert_eq!(ok.regions()[0].block_size, Some(16));
}
