use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use archivefs_memscan::testing::run_contract;
use archivefs_memscan::*;

use super::backend::{
    DiscoveryPlan, FrameWitness, RetroArchStdinBackend, StdinOptions, StepVerdict,
    UnverifiedReason, WitnessSource, WitnessState,
};
use super::child::{FORCE_CLOSED_NOTICE, FinderChild, StopOutcome};
use super::link::Link;
use super::mock::{MockFaults, MockHandle, MockRetroArch};
use super::protocol::*;
use super::session::{FinderEnvironment, generated_config};

// ---------------- protocol ----------------

#[test]
fn request_lines_are_exact() {
    assert_eq!(
        Request::ReadCoreMemory {
            address: 0x5c78,
            len: 2
        }
        .line(),
        "READ_CORE_MEMORY 5c78 2\n"
    );
    assert_eq!(Request::GetStatus.line(), "GET_STATUS\n");
    assert_eq!(Request::FrameAdvance.line(), "FRAMEADVANCE\n");
    assert_eq!(Request::PauseToggle.line(), "PAUSE_TOGGLE\n");
    assert_eq!(Request::Version.line(), "VERSION\n");
    assert_eq!(Request::Quit.line(), "QUIT\n");
}

#[test]
fn memory_replies_parse_strictly() {
    assert_eq!(
        parse_memory("READ_CORE_MEMORY 5c78 3A 00 FF"),
        Parsed::Reply(MemoryReply::Bytes {
            address: 0x5c78,
            bytes: vec![0x3a, 0, 0xff]
        })
    );
    assert_eq!(
        parse_memory("READ_CORE_MEMORY 0"),
        Parsed::Reply(MemoryReply::Bytes {
            address: 0,
            bytes: vec![]
        })
    );
    assert_eq!(
        parse_memory("READ_CORE_MEMORY 10000 -1 no descriptor for address"),
        Parsed::Reply(MemoryReply::Refused {
            address: 0x10000,
            message: "no descriptor for address".into()
        })
    );
    for bad in [
        "READ_CORE_MEMORY 5C78 00",   // upper-case address
        "READ_CORE_MEMORY 05c78 00",  // leading zero
        "READ_CORE_MEMORY 0x5c78 00", // prefix
        "READ_CORE_MEMORY 5c78 0a",   // lower-case byte
        "READ_CORE_MEMORY 5c78  00",  // double space
        "READ_CORE_MEMORY 5c78 000",  // three digits
        "READ_CORE_MEMORY 5c78 00 ",  // trailing space
        "READ_CORE_MEMORY 5c78 -1 ",  // refusal without message
        "READ_CORE_MEMORY 123456789 00",
        "READ_CORE_MEMORY ",
    ] {
        assert!(matches!(parse_memory(bad), Parsed::Malformed(_)), "{bad:?}");
    }
    assert_eq!(
        parse_memory("fuse: READ_CORE_MEMORY 0 00"),
        Parsed::NotThisReply
    );
    assert_eq!(
        parse_memory("GET_STATUS PAUSED a,b,crc32=1"),
        Parsed::NotThisReply
    );
}

#[test]
fn status_replies_parse_strictly() {
    assert_eq!(
        parse_status("GET_STATUS PAUSED zx_spectrum,frogger,crc32=5f827fbc"),
        Parsed::Reply(Status::Content(ContentStatus {
            paused: true,
            system: "zx_spectrum".into(),
            basename: "frogger".into(),
            crc32: 0x5f82_7fbc
        }))
    );
    // A content name with commas keeps them.
    assert!(matches!(
        parse_status("GET_STATUS PLAYING game_boy,Mario, Land,crc32=0"),
        Parsed::Reply(Status::Content(ContentStatus { ref basename, paused: false, .. })) if basename == "Mario, Land"
    ));
    assert_eq!(
        parse_status(CONTENTLESS),
        Parsed::Reply(Status::Contentless)
    );
    for bad in [
        "GET_STATUS RUNNING a,b,crc32=0",
        "GET_STATUS PAUSED a,b",
        "GET_STATUS PAUSED a,,crc32=0",
        "GET_STATUS PAUSED a,b,crc32=00",
        "GET_STATUS PAUSED a,b,crc32=XYZ",
        "GET_STATUS PAUSED nocomma",
    ] {
        assert!(matches!(parse_status(bad), Parsed::Malformed(_)), "{bad:?}");
    }
    assert_eq!(parse_status("1.21.0"), Parsed::NotThisReply);
}

#[test]
fn versions_are_bare_numbers_only() {
    assert_eq!(parse_version("1.21.0"), Some("1.21.0".into()));
    assert_eq!(parse_version("1.21"), Some("1.21".into()));
    for bad in ["1", "v1.21.0", "1.21.0-dev", "1..0", "Fuse 1.6.0", ""] {
        assert_eq!(parse_version(bad), None, "{bad:?}");
    }
}

// ---------------- link ----------------

fn scripted_link(output: &'static [u8]) -> (Link, std::io::PipeWriter) {
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(output).unwrap();
    (Link::new(std::io::sink(), reader), writer)
}

use std::io::Write;

#[test]
fn link_skips_noise_and_counts_it() {
    let (mut link, _w) =
        scripted_link(b"Fuse banner\n\xff\xfe binary\nGET_STATUS PAUSED zx_spectrum,f,crc32=1\n");
    let s = link.expect_status(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        s,
        Status::Content(ContentStatus { paused: true, .. })
    ));
    let noise = link.noise();
    assert_eq!((noise.lines, noise.unreadable), (1, 1));
    assert_eq!(noise.sample, ["Fuse banner"]);
}

#[test]
fn link_breaks_on_out_of_order_and_stays_broken() {
    let (mut link, _w) = scripted_link(b"READ_CORE_MEMORY 0 00\nGET_STATUS PAUSED a,b,crc32=1\n");
    let err = link.expect_status(Duration::from_secs(2)).unwrap_err();
    assert!(
        matches!(err, BackendError::Protocol(ref m) if m.contains("out of order")),
        "{err:?}"
    );
    assert!(link.broken().is_some());
    // The following, valid status is not trusted any more.
    assert!(matches!(
        link.expect_status(Duration::from_secs(1)),
        Err(BackendError::Protocol(_))
    ));
    assert!(link.send(&[Request::GetStatus]).is_err());
}

#[test]
fn link_checks_the_echoed_address() {
    let (mut link, _w) = scripted_link(b"READ_CORE_MEMORY 10 00\n");
    let err = link
        .expect_memory(Duration::from_secs(2), 0x11)
        .unwrap_err();
    assert!(
        matches!(err, BackendError::Protocol(ref m) if m.contains("0x11")),
        "{err:?}"
    );
}

#[test]
fn link_timeout_and_close_break_it() {
    let (mut link, w) = scripted_link(b"");
    assert_eq!(
        link.expect_status(Duration::from_millis(50)),
        Err(BackendError::Timeout)
    );
    drop(w);
    let (mut closed, w2) = scripted_link(b"");
    drop(w2);
    assert_eq!(
        closed.expect_status(Duration::from_secs(2)),
        Err(BackendError::NotRunning)
    );
}

#[test]
fn contentless_without_newline_is_recognised() {
    let (mut link, _w) = scripted_link(b"GET_STATUS CONTENTLESS");
    assert_eq!(
        link.expect_status(Duration::from_secs(2)),
        Ok(Status::Contentless)
    );
}

#[test]
fn malformed_reply_breaks_the_link() {
    let (mut link, _w) = scripted_link(b"READ_CORE_MEMORY 0 0a\n");
    assert!(matches!(
        link.expect_memory(Duration::from_secs(2), 0),
        Err(BackendError::Protocol(_))
    ));
    assert!(link.broken().is_some());
}

#[test]
fn reader_drains_continuously_and_drops_overlong_lines() {
    // Several MiB of noise and one overlong line, written before anyone
    // reads replies: the writer must never block, and the reply after it
    // must still arrive.
    let (reader, mut writer) = std::io::pipe().unwrap();
    let mut link = Link::new(std::io::sink(), reader);
    let writer_thread = std::thread::spawn(move || {
        let line = vec![b'x'; 1000];
        for _ in 0..4000 {
            writer.write_all(&line).unwrap();
            writer.write_all(b"\n").unwrap();
        }
        writer
            .write_all(&vec![b'y'; super::link::MAX_LINE + 10])
            .unwrap();
        writer
            .write_all(b"\nGET_STATUS PLAYING a,b,crc32=2\n")
            .unwrap();
        writer
    });
    let started = Instant::now();
    let _w = writer_thread.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(matches!(
        link.expect_status(Duration::from_secs(5)),
        Ok(Status::Content(ContentStatus { paused: false, .. }))
    ));
    let noise = link.noise();
    assert_eq!(noise.lines, 4000);
    assert_eq!(noise.overlong, 1);
    assert!(noise.sample.len() <= 16);
}

// ---------------- backend over the mock ----------------

fn options() -> StdinOptions {
    let mut o = StdinOptions::new("fuse (mock)", DiscoveryPlan::SIXTY_FOUR_K);
    o.startup_timeout = Duration::from_secs(5);
    o
}

/// Profile witness as given; no witness search (see `connect_searching`).
fn connect(
    mock: MockRetroArch,
    witness: Option<FrameWitness>,
) -> Result<(RetroArchStdinBackend, MockHandle), BackendError> {
    connect_with(mock, witness, false)
}

fn connect_searching(
    mock: MockRetroArch,
    witness: Option<FrameWitness>,
) -> Result<(RetroArchStdinBackend, MockHandle), BackendError> {
    connect_with(mock, witness, true)
}

fn connect_with(
    mock: MockRetroArch,
    witness: Option<FrameWitness>,
    search: bool,
) -> Result<(RetroArchStdinBackend, MockHandle), BackendError> {
    let mut handle = mock.start();
    let stdin = handle.stdin.try_clone().unwrap();
    let stdout = std::mem::replace(&mut handle.stdout, std::io::pipe().unwrap().0);
    let mut o = options();
    o.frame_witness = witness;
    if !search {
        o.witness_search = None;
    }
    RetroArchStdinBackend::connect(Link::new(stdin, stdout), o).map(|b| (b, handle))
}

#[test]
fn connects_discovers_and_leaves_the_game_paused() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    assert_eq!(b.segments().len(), 32);
    assert!(b.segments().iter().all(|&(_, len)| len == 2048));
    assert_eq!(b.regions().len(), 1);
    assert_eq!(b.regions()[0].len, 0x10000);
    assert_eq!(b.regions()[0].kind.provenance, Provenance::NotReported);
    assert!(b.is_paused().unwrap());
    let report = b.report().clone();
    assert_eq!(report.frontend_version.as_deref(), Some("1.21.0"));
    assert_eq!(report.system_label.as_deref(), Some("zx_spectrum"));
    assert_eq!(report.identity.content_crc32, Some(0x5f82_7fbc));
    let caps = *b.capabilities();
    assert_eq!(caps.scan, CapabilityStatus::Measured);
    assert_eq!(caps.pause, CapabilityStatus::Measured);
    assert_eq!(
        caps.frame_advance,
        CapabilityStatus::Untested,
        "no witness, no search"
    );
    for c in [
        caps.write,
        caps.freeze,
        caps.savestate,
        caps.export,
        caps.debugger,
    ] {
        assert_eq!(c, CapabilityStatus::Unsupported);
    }
    assert!(b.noise().lines >= 2, "the banner lines are noise");
}

#[test]
fn passes_the_contract() {
    for check in [None, Some(FrameWitness::SPECTRUM_FRAMES)] {
        let (mut b, _h) = connect(MockRetroArch::spectrum(), check).unwrap();
        let report = run_contract(&mut b, &ReadOptions::default());
        assert!(report.passed(), "{check:?}: {:?}", report.failures());
    }
}

#[test]
fn frame_steps_are_counted_and_verified() {
    let (mut b, _h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert_eq!(b.capabilities().frame_advance, CapabilityStatus::Measured);
    let start = b.frame_count().unwrap().unwrap();
    assert_eq!(start.basis, FrameBasis::CountedVerified);
    let frames_at = |b: &mut RetroArchStdinBackend| {
        let r = b.read(0x5C78, 2).unwrap();
        u16::from_le_bytes([r.bytes[0], r.bytes[1]])
    };
    let before = frames_at(&mut b);
    for _ in 0..10 {
        b.frame_advance().unwrap();
    }
    let after = b.frame_count().unwrap().unwrap();
    assert_eq!(after.value, start.value + 10);
    assert_eq!(after.epoch, start.epoch);
    assert_eq!(frames_at(&mut b), before.wrapping_add(10));
    // Resuming ends the count; pausing starts a new epoch.
    b.resume().unwrap();
    assert_eq!(b.frame_count().unwrap(), None);
    b.pause().unwrap();
    let next = b.frame_count().unwrap().unwrap();
    assert_eq!((next.value, next.epoch), (0, start.epoch + 1));
}

#[test]
fn unverified_counts_without_a_witness() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    b.frame_advance().unwrap();
    assert_eq!(
        b.frame_count().unwrap().unwrap().basis,
        FrameBasis::CountedUnverified
    );
}

#[test]
fn verified_steps_with_the_profile_witness() {
    let (mut b, _h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(
        b.witness(),
        WitnessState::Trusted {
            source: WitnessSource::Profile,
            ..
        }
    ));
    b.frame_advance().unwrap();
    assert_eq!(b.last_step(), Some(StepVerdict::Verified));
    assert_eq!(
        b.frame_count().unwrap().unwrap().basis,
        FrameBasis::CountedVerified
    );
}

#[test]
fn frozen_frames_is_unverified_and_stepping_still_works() {
    let faults = MockFaults {
        frozen_frames: true,
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(
        b.witness(),
        WitnessState::Candidate { exact_ticks: 0, .. }
    ));
    assert_eq!(b.capabilities().frame_advance, CapabilityStatus::Untested);
    for _ in 0..5 {
        b.frame_advance().unwrap();
        assert_eq!(
            b.last_step(),
            Some(StepVerdict::Unverified(UnverifiedReason::WitnessFrozen))
        );
    }
    let count = b.frame_count().unwrap().unwrap();
    assert_eq!(
        (count.value, count.basis),
        (5, FrameBasis::CountedUnverified)
    );
}

#[test]
fn no_witness_at_all_is_unverified() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    assert_eq!(b.witness(), WitnessState::None);
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(UnverifiedReason::NoWitness))
    );
}

#[test]
fn witness_search_finds_the_games_own_counter() {
    let faults = MockFaults {
        frozen_frames: true,
        game_counter: Some(0x9123),
        ..MockFaults::default()
    };
    let (mut b, _h) = connect_searching(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    match b.witness() {
        WitnessState::Trusted {
            witness,
            source: WitnessSource::FoundByScan,
        } => {
            assert_eq!((witness.address, witness.width), (0x9123, 1));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(b.capabilities().frame_advance, CapabilityStatus::Measured);
    b.frame_advance().unwrap();
    assert_eq!(b.last_step(), Some(StepVerdict::Verified));
}

#[test]
fn witness_search_without_a_counter_falls_to_unverified() {
    let faults = MockFaults {
        frozen_frames: true,
        ..MockFaults::default()
    };
    let (mut b, _h) =
        connect_searching(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    assert_eq!(b.witness(), WitnessState::None);
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(UnverifiedReason::NoWitness))
    );
}

#[test]
fn a_trusted_witness_that_disagrees_contradicts_and_is_refused() {
    // FRAMES ticks once per frame through the 3 setup steps, then twice.
    let faults = MockFaults {
        frames_jump_after_steps: Some(3),
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(b.witness(), WitnessState::Trusted { .. }));
    let mut result = Ok(());
    for _ in 0..200 {
        result = b.frame_advance();
        if result.is_err() {
            break;
        }
    }
    let err = result.unwrap_err();
    assert!(
        matches!(err, BackendError::Protocol(ref m) if m.starts_with("contradicted")),
        "{err:?}"
    );
    assert_eq!(b.frame_count().unwrap(), None, "the count ends");
}

#[test]
fn a_found_witness_that_disagrees_is_only_unverified() {
    // Setup takes 3 (profile trial) + 4 (search) + 3 (trust) = 10 steps.
    let faults = MockFaults {
        frozen_frames: true,
        game_counter: Some(0x9123),
        game_counter_jump_after_steps: Some(10),
        ..MockFaults::default()
    };
    let (mut b, _h) = connect_searching(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(
        b.witness(),
        WitnessState::Trusted {
            source: WitnessSource::FoundByScan,
            ..
        }
    ));
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(
            UnverifiedReason::WitnessIrregular { moved: 2 }
        ))
    );
    assert!(matches!(
        b.witness(),
        WitnessState::Candidate {
            source: WitnessSource::FoundByScan,
            exact_ticks: 0,
            ..
        }
    ));
    assert_eq!(
        b.frame_count().unwrap().unwrap().basis,
        FrameBasis::CountedUnverified
    );
}

#[test]
fn a_search_candidate_that_changes_while_paused_is_rejected() {
    // 0x0100 rises by one per step (one read per snapshot) but also moves
    // between two paused snapshots; it is lower than the real counter.
    let faults = MockFaults {
        frozen_frames: true,
        read_ticker: Some(0x0100),
        game_counter: Some(0x9123),
        ..MockFaults::default()
    };
    let (b, _h) = connect_searching(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    match b.witness() {
        WitnessState::Trusted {
            witness,
            source: WitnessSource::FoundByScan,
        } => assert_eq!(witness.address, 0x9123),
        other => panic!("{other:?}"),
    }
    // Without the real counter nothing qualifies.
    let faults = MockFaults {
        frozen_frames: true,
        read_ticker: Some(0x0100),
        ..MockFaults::default()
    };
    let (b, _h) = connect_searching(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    assert_eq!(b.witness(), WitnessState::None);
}

#[test]
fn an_untrusted_witness_that_moves_irregularly_is_only_unverified() {
    let faults = MockFaults {
        frames_jump_after_steps: Some(0),
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(b.witness(), WitnessState::Candidate { .. }));
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(
            UnverifiedReason::WitnessIrregular { moved: 2 }
        ))
    );
}

#[test]
fn a_step_that_did_not_run_looks_frozen() {
    // Documented limit: indistinguishable from a frozen witness.
    let faults = MockFaults {
        frame_advance_stuck: true,
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(UnverifiedReason::WitnessFrozen))
    );
}

#[test]
fn differential_on_unverified_intervals_runs_with_the_lower_confidence_label() {
    let faults = MockFaults {
        frozen_frames: true,
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    let idn = b.identity().unwrap();
    let take = |b: &mut RetroArchStdinBackend, steps: u32| {
        for _ in 0..steps {
            b.frame_advance().unwrap();
        }
        take_snapshot(
            b,
            &idn,
            None,
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .unwrap()
    };
    let a1 = take(&mut b, 0);
    let a2 = take(&mut b, 2);
    let bb = take(&mut b, 2);
    let r = differential(
        AabSnapshots {
            a1: &a1,
            a2: &a2,
            b: &bb,
            stated: None,
        },
        &ScanSpec::new(ValueType::U8),
        &Narrow::Changed,
        &CandidateLimits::default(),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(r.frames_per_interval, 2);
    assert_eq!(r.interval_evidence, IntervalEvidence::StatedUnverified);
    assert!(r.interval_evidence.is_lower_confidence());
    assert_eq!(r.interval_evidence.label(), "stated, unverified");
}

#[test]
fn frame_step_while_running_is_refused() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    b.resume().unwrap();
    assert!(matches!(b.frame_advance(), Err(BackendError::Refused(_))));
}

#[test]
fn reply_lengths_are_checked_exactly() {
    // Discovery itself sees the short replies as boundaries; reads after it
    // must match the discovered map exactly.
    let (mut b, h) = connect(MockRetroArch::spectrum(), None).unwrap();
    let r = b.read(0x7f0, 0x100).unwrap();
    assert_eq!(r.bytes.len(), 0x10, "stops at the 2 KiB descriptor end");
    drop(h);
    let faults = MockFaults {
        short_by_one: true,
        ..MockFaults::default()
    };
    // With every reply one byte short the map is discovered wrongly-sized
    // blocks; reading across what discovery saw still has to match exactly.
    if let Ok((mut b, _h)) = connect(MockRetroArch::spectrum().with_faults(faults), None) {
        let seg = b.segments()[0];
        let err = b.read(seg.0, seg.1 as usize).unwrap_err();
        assert!(
            matches!(err, BackendError::Protocol(ref m) if m.contains("expected exactly")),
            "{err:?}"
        );
    }
}

#[test]
fn reads_outside_the_map_are_refused() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    assert!(matches!(b.read(0x10000, 1), Err(BackendError::Refused(_))));
    assert!(matches!(
        b.read(0x1_0000_0000, 1),
        Err(BackendError::Refused(_))
    ));
    assert!(matches!(b.read(0, 0), Err(BackendError::Refused(_))));
}

#[test]
fn contentless_retroarch_is_refused() {
    let faults = MockFaults {
        contentless: true,
        ..MockFaults::default()
    };
    let err = connect(MockRetroArch::spectrum().with_faults(faults), None)
        .err()
        .unwrap();
    assert!(
        matches!(err, BackendError::Refused(ref m) if m.contains("without a game")),
        "{err:?}"
    );
}

#[test]
fn noise_glued_to_a_reply_is_never_parsed() {
    let faults = MockFaults {
        glue_noise: true,
        ..MockFaults::default()
    };
    let err = connect(MockRetroArch::spectrum().with_faults(faults), None)
        .err()
        .unwrap();
    assert_eq!(
        err,
        BackendError::Timeout,
        "the glued line is noise, so no reply came"
    );
}

#[test]
fn unknown_value_scan_finds_frames_through_the_adapter() {
    let (mut b, _h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    let idn = b.identity().unwrap();
    let take = |b: &mut RetroArchStdinBackend| {
        take_snapshot(
            b,
            &idn,
            None,
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .unwrap()
    };
    let spec = ScanSpec {
        byte_order: Some(ByteOrder::Little),
        ..ScanSpec::new(ValueType::U16)
    };
    let s0 = take(&mut b);
    let mut set = initial_scan(
        &s0,
        &spec,
        &InitialScan::Unknown,
        &CandidateLimits::default(),
        &Cancellation::new(),
    )
    .unwrap();
    let mut prev = s0;
    for _ in 0..3 {
        b.frame_advance().unwrap();
        let cur = take(&mut b);
        set = narrow(
            &set,
            &prev,
            &cur,
            &Narrow::IncreasedBy(Value::U16(1)),
            &CandidateLimits::default(),
            &Cancellation::new(),
        )
        .unwrap();
        prev = cur;
    }
    assert_eq!(set.iter().map(|c| c.address).collect::<Vec<_>>(), [0x5C78]);
}

#[test]
fn differential_with_counted_frames_is_verified() {
    let (mut b, _h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    let idn = b.identity().unwrap();
    let take = |b: &mut RetroArchStdinBackend, steps: u32| {
        for _ in 0..steps {
            b.frame_advance().unwrap();
        }
        take_snapshot(
            b,
            &idn,
            None,
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .unwrap()
    };
    let a1 = take(&mut b, 0);
    let a2 = take(&mut b, 3);
    let bb = take(&mut b, 3);
    let r = differential(
        AabSnapshots {
            a1: &a1,
            a2: &a2,
            b: &bb,
            stated: None,
        },
        &ScanSpec::new(ValueType::U8),
        &Narrow::Changed,
        &CandidateLimits::default(),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(r.frames_per_interval, 3);
    assert_eq!(r.interval_evidence, IntervalEvidence::Verified);
    // The frame counter changes in both intervals, so it is noise; nothing
    // else changed, so nothing survives.
    assert!(r.candidates.is_empty());
}

// ---------------- child (local stop) ----------------

fn sh(
    script: &str,
) -> (
    FinderChild,
    std::process::ChildStdin,
    std::process::ChildStdout,
) {
    FinderChild::spawn(
        Path::new("/bin/sh"),
        &[OsString::from("-c"), OsString::from(script)],
        &[(OsString::from("PATH"), OsString::from("/usr/bin:/bin"))],
    )
    .unwrap()
}

#[test]
fn stop_closes_on_quit() {
    let (mut child, mut stdin, _out) = sh("read line; [ \"$line\" = QUIT ] && exit 0; exit 9");
    let outcome = child.stop(
        Some(&mut stdin),
        Duration::from_secs(5),
        Duration::from_secs(3),
    );
    assert!(
        matches!(outcome, StopOutcome::ClosedOnQuit(s) if s.success()),
        "{outcome:?}"
    );
    assert_eq!(outcome.notice(), None);
}

#[test]
fn stop_sends_one_sigterm_when_quit_is_ignored() {
    let (mut child, mut stdin, _out) = sh("while read line; do :; done");
    let started = Instant::now();
    let outcome = child.stop(
        Some(&mut stdin),
        Duration::from_millis(300),
        Duration::from_secs(3),
    );
    assert!(
        matches!(outcome, StopOutcome::ForceClosed(_)),
        "{outcome:?}"
    );
    assert_eq!(outcome.notice(), Some(FORCE_CLOSED_NOTICE));
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn stop_never_sends_more_than_one_signal() {
    // Ignores QUIT and SIGTERM; ends only when its stdin closes.
    let (mut child, mut stdin, _out) = sh("trap '' TERM; while read line; do :; done");
    let outcome = child.stop(
        Some(&mut stdin),
        Duration::from_millis(200),
        Duration::from_millis(500),
    );
    assert!(
        matches!(outcome, StopOutcome::StillRunning { .. }),
        "{outcome:?}"
    );
    assert!(outcome.notice().unwrap().contains("did not close"));
    // A second stop sends nothing more and still reports it running.
    let again = child.stop(None, Duration::ZERO, Duration::from_millis(200));
    assert!(
        matches!(again, StopOutcome::StillRunning { .. }),
        "{again:?}"
    );
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let o = child.stop(None, Duration::ZERO, Duration::from_millis(100));
        if matches!(o, StopOutcome::AlreadyExited(_)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the test child did not exit on EOF"
        );
    }
}

#[test]
fn stop_reports_an_already_exited_child() {
    let (mut child, _stdin, _out) = sh("exit 3");
    std::thread::sleep(Duration::from_millis(200));
    let outcome = child.stop(None, Duration::ZERO, Duration::ZERO);
    assert!(
        matches!(outcome, StopOutcome::AlreadyExited(s) if s.code() == Some(3)),
        "{outcome:?}"
    );
}

#[test]
fn child_gets_exactly_the_given_environment_and_never_a_proxy() {
    let env = [
        (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
        (
            OsString::from("HOME"),
            OsString::from("/nonexistent-scratch"),
        ),
        (
            OsString::from("https_proxy"),
            OsString::from("http://proxy.invalid:1"),
        ),
        (
            OsString::from("ALL_PROXY"),
            OsString::from("socks://proxy.invalid:1"),
        ),
    ];
    let (mut child, mut stdin, mut out) = FinderChild::spawn(
        Path::new("/bin/sh"),
        &[OsString::from("-c"), OsString::from("env; read x")],
        &env,
    )
    .unwrap();
    let mut text = String::new();
    // `env` prints, then waits on stdin; read what it printed.
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let _ = child.stop(
        Some(&mut stdin),
        Duration::from_secs(5),
        Duration::from_secs(3),
    );
    drop(stdin);
    text.push_str(&reader.join().unwrap());
    let names: Vec<&str> = text
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    // `sh` may add its own PWD/SHLVL/_; nothing else and never a proxy.
    assert!(
        sorted
            .iter()
            .all(|n| ["PATH", "HOME", "PWD", "SHLVL", "_", "OLDPWD"].contains(n)),
        "{names:?}"
    );
    assert!(!text.to_lowercase().contains("proxy"), "{text}");
}

#[test]
fn relative_program_is_refused() {
    let err = FinderChild::spawn(Path::new("sh"), &[], &[]).err().unwrap();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

// ---------------- session config and environment ----------------

#[test]
fn environment_is_exactly_the_five_names() {
    let env = FinderEnvironment {
        display: Some(":77".into()),
        wayland_display: None,
        xdg_runtime_dir: Some("/run/user/1000".into()),
        home: "/scratch/home".into(),
        path: "/usr/bin:/bin".into(),
    };
    let names: Vec<OsString> = env.pairs().into_iter().map(|(k, _)| k).collect();
    assert_eq!(
        names,
        ["DISPLAY", "XDG_RUNTIME_DIR", "HOME", "PATH"].map(OsString::from)
    );
    assert_eq!(
        FinderEnvironment::NAMES,
        [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
            "HOME",
            "PATH"
        ]
    );
}

#[test]
fn generated_config_keeps_everything_in_scratch_and_off_the_network() {
    let scratch = PathBuf::from("/scratch/s1");
    let text = generated_config(&scratch, &scratch.join("system")).unwrap();
    let value = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{key} = ")))
            .unwrap_or_else(|| panic!("{key} missing"))
            .to_string()
    };
    for key in [
        "savefile_directory",
        "savestate_directory",
        "system_directory",
        "log_dir",
        "cheat_database_path",
        "cache_directory",
        "core_options_path",
    ] {
        assert!(value(key).starts_with("\"/scratch/s1/"), "{key}");
    }
    for key in [
        "network_cmd_enable",
        "config_save_on_exit",
        "cheevos_enable",
        "network_on_demand_thumbnails",
        "savestate_auto_load",
        "savestate_auto_save",
        "savestates_in_content_dir",
        "savefiles_in_content_dir",
        "auto_overrides_enable",
        "pause_nonactive",
        "apply_cheats_after_load",
    ] {
        assert_eq!(value(key), "\"false\"", "{key}");
    }
    assert_eq!(value("stdin_cmd_enable"), "\"true\"");
    assert!(generated_config(Path::new("/bad\"path"), Path::new("/s")).is_err());
}

#[test]
fn session_prepare_seeds_overrides_and_refuses_reuse() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let seed = root.path().join("seed.cfg");
    std::fs::write(&seed, "video_driver = \"gl\"\nsavestate_directory = \"/real/states\"\nnetwork_cmd_enable = \"true\"\n").unwrap();
    let launch = super::session::FinderLaunch {
        program: PathBuf::from("/usr/bin/retroarch"),
        program_args: vec![],
        core: PathBuf::from("/cores/fuse_libretro.so"),
        content: root.path().join("frogger.tzx"),
        seed_config: Some(seed.clone()),
        system_directory: None,
        scratch: scratch.clone(),
        environment: FinderEnvironment {
            display: None,
            wayland_display: None,
            xdg_runtime_dir: None,
            home: "/h".into(),
            path: "/usr/bin".into(),
        },
        options: options(),
        quit_wait: Duration::from_secs(4),
        term_wait: Duration::from_secs(3),
    };
    let (config, args, _) = super::session::prepare(&launch).unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("video_driver = \"gl\""));
    assert!(!text.contains("/real/states"));
    assert!(!text.contains("network_cmd_enable = \"true\""));
    assert_eq!(args[0], "--config");
    assert_eq!(args[3], "/cores/fuse_libretro.so");
    // The seed was only read.
    assert!(
        std::fs::read_to_string(&seed)
            .unwrap()
            .contains("/real/states")
    );
    // A used scratch folder is refused.
    assert!(matches!(
        super::session::prepare(&launch),
        Err(super::session::FinderStartError::Scratch(_))
    ));
    // linuxraw takes stdin.
    let s2 = root.path().join("s2");
    std::fs::create_dir(&s2).unwrap();
    std::fs::write(&seed, "input_driver = \"linuxraw\"\n").unwrap();
    let mut l2 = launch.clone();
    l2.scratch = s2;
    assert!(matches!(
        super::session::prepare(&l2),
        Err(super::session::FinderStartError::Config(_))
    ));
}

// ---------------- live, in the spike sandbox (ignored) ----------------

/// Runs only when `EMUWIZ_FINDER_LIVE_SPEC` names a spec file (key=value
/// lines: program, arg (repeatable), core, content, scratch, seed, system,
/// display, xdg_runtime_dir, home, path). Prints a report.
#[test]
#[ignore = "needs RetroArch and a sandbox; see EMUWIZ_FINDER_LIVE_SPEC"]
fn live_fuse_session() {
    let spec_path = std::env::var_os("EMUWIZ_FINDER_LIVE_SPEC").expect("EMUWIZ_FINDER_LIVE_SPEC");
    let spec = std::fs::read_to_string(spec_path).unwrap();
    let get = |k: &str| {
        spec.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .map(str::to_string)
    };
    let args: Vec<OsString> = spec
        .lines()
        .filter_map(|l| l.strip_prefix("arg="))
        .map(OsString::from)
        .collect();
    let mut opts = StdinOptions::new("fuse_libretro", DiscoveryPlan::SIXTY_FOUR_K);
    opts.frame_witness = Some(FrameWitness::SPECTRUM_FRAMES);
    let launch = super::session::FinderLaunch {
        program: PathBuf::from(get("program").unwrap()),
        program_args: args,
        core: PathBuf::from(get("core").unwrap()),
        content: PathBuf::from(get("content").unwrap()),
        seed_config: get("seed").map(PathBuf::from),
        system_directory: get("system").map(PathBuf::from),
        scratch: PathBuf::from(get("scratch").unwrap()),
        environment: FinderEnvironment {
            display: get("display").map(OsString::from),
            wayland_display: None,
            xdg_runtime_dir: get("xdg_runtime_dir").map(OsString::from),
            home: get("home").unwrap().into(),
            path: get("path").unwrap().into(),
        },
        options: opts,
        quit_wait: super::QUIT_WAIT,
        term_wait: super::TERM_WAIT,
    };
    eprintln!(
        "LIVE env names: {:?}",
        launch
            .environment
            .pairs()
            .iter()
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>()
    );
    let started = Instant::now();
    let mut session = match super::session::FinderSession::start(launch) {
        Ok(s) => s,
        Err(e) => {
            if let super::session::FinderStartError::Connect { stderr, .. } = &e {
                eprintln!("LIVE stderr: {}", String::from_utf8_lossy(stderr));
            }
            panic!("LIVE start failed: {e}");
        }
    };
    eprintln!(
        "LIVE connected in {:?}, pid {}",
        started.elapsed(),
        session.pid()
    );
    let b = session.backend();
    eprintln!("LIVE report: {:?}", b.report());
    eprintln!(
        "LIVE segments: {} (first {:?})",
        b.segments().len(),
        b.segments().first()
    );
    eprintln!("LIVE capabilities: {:?}", b.capabilities());
    eprintln!("LIVE witness: {:?}", b.witness());
    let contract = run_contract(b, &ReadOptions::default());
    eprintln!("LIVE contract failures: {:?}", contract.failures());
    let frames_at = |b: &mut RetroArchStdinBackend| {
        let r = b.read(0x5C78, 2).unwrap();
        u16::from_le_bytes([r.bytes[0], r.bytes[1]])
    };
    b.pause().unwrap();
    let f0 = frames_at(b);
    let c0 = b.frame_count().unwrap().unwrap();
    for _ in 0..20 {
        b.frame_advance().unwrap();
    }
    let f1 = frames_at(b);
    let c1 = b.frame_count().unwrap().unwrap();
    eprintln!(
        "LIVE 20 steps: FRAMES {f0} -> {f1}, count {} -> {} ({:?}), last step {:?}",
        c0.value,
        c1.value,
        c1.basis,
        b.last_step()
    );
    let idn = b.identity().unwrap();
    let take = |b: &mut RetroArchStdinBackend| {
        take_snapshot(
            b,
            &idn,
            None,
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .unwrap()
    };
    let spec_u16 = ScanSpec {
        byte_order: Some(ByteOrder::Little),
        ..ScanSpec::new(ValueType::U16)
    };
    let t = Instant::now();
    let s0 = take(b);
    let snap_time = t.elapsed();
    let mut set = initial_scan(
        &s0,
        &spec_u16,
        &InitialScan::Unknown,
        &CandidateLimits::default(),
        &Cancellation::new(),
    )
    .unwrap();
    let mut prev = s0;
    for _ in 0..3 {
        b.frame_advance().unwrap();
        let cur = take(b);
        set = narrow(
            &set,
            &prev,
            &cur,
            &Narrow::IncreasedBy(Value::U16(1)),
            &CandidateLimits::default(),
            &Cancellation::new(),
        )
        .unwrap();
        prev = cur;
    }
    let found: Vec<u64> = set.iter().map(|c| c.address).collect();
    eprintln!("LIVE snapshot took {snap_time:?}; unknown-value scan survivors: {found:x?}");
    eprintln!("LIVE noise: {:?}", b.noise());
    let (stop, stderr) = session.stop();
    eprintln!(
        "LIVE stop: {stop:?} notice {:?}; stderr {} bytes",
        stop.notice(),
        stderr.len()
    );
    assert!(contract.passed(), "{:?}", contract.failures());
    assert_eq!(f1, f0.wrapping_add(20));
    assert_eq!(c1.value, c0.value + 20);
    assert!(found.contains(&0x5C78), "{found:x?}");
}
