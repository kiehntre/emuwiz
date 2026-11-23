//! Engine behaviour against the scripted fake backend.

mod common;

use std::cell::RefCell;

use archivefs_memscan::testing::{BankWindow, FakeBackend, Fault, FrameCounter};
use archivefs_memscan::*;
use common::*;

// ---------- regions ----------

#[test]
fn region_range_checks_reject_overflow_and_edges() {
    let r = Region::unknown(RegionId(0), 0x100, 0x10);
    assert!(r.contains_range(0x100, 0x10));
    assert!(!r.contains_range(0x0ff, 1));
    assert!(!r.contains_range(0x10f, 2));
    assert!(!r.contains_range(u64::MAX, 2));
    assert_eq!(Region::unknown(RegionId(0), u64::MAX, 2).end(), None);
}

#[test]
fn unknown_region_reports_nothing_as_known() {
    let r = Region::unknown(RegionId(0), 0, 1);
    for p in [
        r.domain.provenance,
        r.bank.provenance,
        r.kind.provenance,
        r.byte_order.provenance,
        r.writable.provenance,
    ] {
        assert_eq!(p, Provenance::NotReported);
    }
    assert_eq!(r.exportability(), Exportability::BankUnknown);
}

#[test]
fn exportability_needs_known_bank_and_ram() {
    let mut r = ram(0, 0, 1, ByteOrder::Little);
    assert_eq!(r.exportability(), Exportability::NotBlocked);
    r.kind.value = MemoryKind::Rom;
    assert_eq!(r.exportability(), Exportability::NotRam);
    r.kind.value = MemoryKind::Mmio;
    assert_eq!(r.exportability(), Exportability::NotRam);
    r.kind.value = MemoryKind::Unknown;
    assert_eq!(r.exportability(), Exportability::KindUnknown);
    r.kind.value = MemoryKind::Ram;
    r.bank.value = BankIdentity::Banked {
        selector_known: false,
        bank: None,
    };
    assert_eq!(r.exportability(), Exportability::BankUnknown);
    r.bank.value = BankIdentity::Banked {
        selector_known: true,
        bank: None,
    };
    assert_eq!(r.exportability(), Exportability::BankUnknown);
    r.bank.value = BankIdentity::Banked {
        selector_known: true,
        bank: Some(3),
    };
    assert_eq!(r.exportability(), Exportability::NotBlocked);
}

#[test]
fn capabilities_only_measured_is_usable() {
    assert!(CapabilityStatus::Measured.is_usable());
    assert!(!CapabilityStatus::Untested.is_usable());
    assert!(!CapabilityStatus::Unsupported.is_usable());
    let c = Capabilities::untested();
    assert_eq!(c.scan, CapabilityStatus::Untested);
    assert_eq!(c.debugger, CapabilityStatus::Untested);
}

#[test]
fn result_stage_labels_never_say_cheat_before_stage_four() {
    for s in [
        ResultStage::AddressDiscovered,
        ResultStage::LiveWriteTested,
        ResultStage::BehaviourVerified,
    ] {
        assert!(!s.label().to_lowercase().contains("cheat"), "{s:?}");
    }
    assert!(ResultStage::AddressDiscovered < ResultStage::NativeExportVerified);
}

// ---------- values ----------

#[test]
fn decodes_every_type_in_both_orders() {
    let b = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x88];
    use ByteOrder::{Big, Little};
    assert_eq!(
        Value::decode(ValueType::U8, &b[..1], ByteOrder::Unknown),
        Some(Value::U8(1))
    );
    assert_eq!(
        Value::decode(ValueType::I8, &[0xff], ByteOrder::Unknown),
        Some(Value::I8(-1))
    );
    assert_eq!(
        Value::decode(ValueType::U16, &b[..2], Little),
        Some(Value::U16(0x0201))
    );
    assert_eq!(
        Value::decode(ValueType::U16, &b[..2], Big),
        Some(Value::U16(0x0102))
    );
    assert_eq!(
        Value::decode(ValueType::I16, &[0xfe, 0xff], Little),
        Some(Value::I16(-2))
    );
    assert_eq!(
        Value::decode(ValueType::U32, &b[..4], Big),
        Some(Value::U32(0x0102_0304))
    );
    assert_eq!(
        Value::decode(ValueType::I32, &[0xff; 4], Big),
        Some(Value::I32(-1))
    );
    assert_eq!(
        Value::decode(ValueType::U64, &b, Little),
        Some(Value::U64(0x8807_0605_0403_0201))
    );
    assert_eq!(
        Value::decode(ValueType::I64, &b, Little),
        Some(Value::I64(0x8807_0605_0403_0201_u64 as i64))
    );
    assert_eq!(
        Value::decode(ValueType::F32, &1.5f32.to_be_bytes(), Big),
        Some(Value::F32(1.5))
    );
    assert_eq!(
        Value::decode(ValueType::F64, &(-2.25f64).to_le_bytes(), Little),
        Some(Value::F64(-2.25))
    );
}

#[test]
fn decoding_refuses_unknown_order_and_wrong_length() {
    assert_eq!(
        Value::decode(ValueType::U16, &[1, 2], ByteOrder::Unknown),
        None
    );
    assert_eq!(
        Value::decode(ValueType::U32, &[1, 2], ByteOrder::Little),
        None
    );
    assert_eq!(Value::decode(ValueType::U8, &[], ByteOrder::Little), None);
}

#[test]
fn value_type_properties() {
    let all = [
        ValueType::U8,
        ValueType::I8,
        ValueType::U16,
        ValueType::I16,
        ValueType::U32,
        ValueType::I32,
        ValueType::U64,
        ValueType::I64,
        ValueType::F32,
        ValueType::F64,
    ];
    let widths: Vec<usize> = all.iter().map(|t| t.width()).collect();
    assert_eq!(widths, [1, 1, 2, 2, 4, 4, 8, 8, 4, 8]);
    assert!(all.iter().all(|t| t.natural_alignment() == t.width()));
    assert_eq!(all.iter().filter(|t| t.is_float()).count(), 2);
    assert!(!ValueType::U32.is_signed() && ValueType::I8.is_signed());
    assert_eq!(Value::I16(-1).to_bits(), 0xffff);
    assert_eq!(Value::F32(-0.0).to_bits(), 0x8000_0000);
    assert_eq!(Value::U64(u64::MAX).as_i128(), Some(u64::MAX as i128));
    assert_eq!(Value::F64(1.0).as_i128(), None);
    assert_eq!(Value::U8(1).as_f64(), None);
}

// ---------- read loop ----------

#[test]
fn read_loop_continues_from_returned_length_and_records_boundaries() {
    let mut b = fake64k().with_block_size(2048);
    b.pause().unwrap();
    let region = b.regions()[0].clone();
    let seen = RefCell::new(Vec::new());
    let progress = |p: &Progress| seen.borrow_mut().push(p.bytes_done);
    let read = read_range(
        &mut b,
        &region,
        0,
        0x10000,
        &ReadOptions::default(),
        &progress,
        &none(),
    )
    .unwrap();
    assert_eq!(read.bytes.len(), 0x10000);
    assert_eq!(b.reads(), 32);
    assert_eq!(read.largest_reply, 2048);
    // Every reply but the last ends short of the prime request; the last asks
    // for exactly what remains.
    assert_eq!(read.short_reply_ends.len(), 31);
    assert_eq!(read.short_reply_ends[0], 0x800);
    let seen = seen.into_inner();
    assert!(seen.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(*seen.last().unwrap(), 0x10000);
}

#[test]
fn read_loop_small_cap_splits_inside_blocks() {
    let mut b = fake64k().with_block_size(2048);
    b.pause().unwrap();
    let region = b.regions()[0].clone();
    let opts = ReadOptions { request_cap: 1000 };
    let read = read_range(&mut b, &region, 0, 4096, &opts, &NoProgress, &none()).unwrap();
    // 1000, 1000, 48 (short: block end), 1000, 1000, 48 (exactly what remained).
    assert_eq!(b.reads(), 6);
    assert_eq!(read.short_reply_ends, vec![2048]);
}

#[test]
fn read_loop_rejects_bad_input() {
    let mut b = fake64k();
    let region = b.regions()[0].clone();
    let r = |b: &mut FakeBackend, s, l, cap| {
        read_range(
            b,
            &region,
            s,
            l,
            &ReadOptions { request_cap: cap },
            &NoProgress,
            &none(),
        )
    };
    assert_eq!(r(&mut b, 0, 1, 0), Err(ReadError::InvalidRequestCap));
    assert_eq!(
        r(&mut b, 0, 0, 16),
        Err(ReadError::InvalidRange { start: 0, len: 0 })
    );
    assert_eq!(
        r(&mut b, 0xffff, 2, 16),
        Err(ReadError::InvalidRange {
            start: 0xffff,
            len: 2
        })
    );
    assert_eq!(b.reads(), 0);
}

#[test]
fn read_loop_verifies_every_reply() {
    let region = fake64k().regions()[0].clone();
    let cases = [
        (
            Fault::WrongEcho,
            ReadError::EchoMismatch {
                requested: 0,
                echoed: 1,
            },
        ),
        (Fault::EmptyReply, ReadError::EmptyReply { addr: 0 }),
        (
            Fault::Overlong,
            ReadError::Overlong {
                addr: 0,
                requested: 16,
                returned: 17,
            },
        ),
        (
            Fault::Refuse,
            ReadError::Backend {
                addr: 0,
                source: BackendError::Refused("fault injected".into()),
            },
        ),
        (
            Fault::Timeout,
            ReadError::Backend {
                addr: 0,
                source: BackendError::Timeout,
            },
        ),
    ];
    for (fault, want) in cases {
        let mut b = fake64k();
        b.inject_fault(fault);
        let got = read_range(
            &mut b,
            &region,
            0,
            16,
            &ReadOptions { request_cap: 16 },
            &NoProgress,
            &none(),
        );
        assert_eq!(got, Err(want), "{fault:?}");
    }
}

#[test]
fn read_loop_honours_cancellation() {
    let mut b = fake64k();
    let region = b.regions()[0].clone();
    let cancel = Cancellation::new();
    cancel.cancel();
    assert!(cancel.is_cancelled());
    let got = read_range(
        &mut b,
        &region,
        0,
        16,
        &ReadOptions::default(),
        &NoProgress,
        &cancel,
    );
    assert_eq!(got, Err(ReadError::Cancelled));
    assert_eq!(b.reads(), 0);
}

#[test]
fn error_messages_are_plain() {
    assert!(SnapshotError::NotPaused.to_string().contains("paused"));
    assert!(
        ReadError::EmptyReply { addr: 0x10 }
            .to_string()
            .contains("0x10")
    );
    assert!(
        CandidateError::Overflow {
            needed: 2,
            limit: 1
        }
        .to_string()
        .contains("too many")
    );
    assert!(
        ScanError::ByteOrderRequired(RegionId(3))
            .to_string()
            .contains("byte order")
    );
    assert!(
        BackendError::NotRunning
            .to_string()
            .contains("no longer running")
    );
    assert!(
        DifferentialError::FrameIntervalZero
            .to_string()
            .contains("at least 1")
    );
}

// ---------- snapshots ----------

#[test]
fn snapshot_requires_pause() {
    let mut b = fake64k();
    let idn = b.identity().unwrap();
    let got = take_snapshot(
        &mut b,
        &idn,
        None,
        &SnapshotOptions::default(),
        &NoProgress,
        &none(),
    );
    assert_eq!(got.unwrap_err(), SnapshotError::NotPaused);
}

#[test]
fn snapshot_detects_a_backend_that_ignores_pause() {
    let mut b = fake64k().ignoring_pause();
    b.pause().unwrap();
    let idn = b.identity().unwrap();
    let got = take_snapshot(
        &mut b,
        &idn,
        None,
        &SnapshotOptions::default(),
        &NoProgress,
        &none(),
    );
    assert_eq!(got.unwrap_err(), SnapshotError::ResumedDuringSnapshot);
}

#[test]
fn snapshot_refuses_other_content() {
    let mut b = fake64k();
    b.pause().unwrap();
    let got = take_snapshot(
        &mut b,
        &id("other"),
        None,
        &SnapshotOptions::default(),
        &NoProgress,
        &none(),
    );
    assert!(matches!(got, Err(SnapshotError::IdentityChanged { .. })));
}

#[test]
fn snapshot_bounds_and_selection() {
    let mut io = Region::unknown(RegionId(1), 0x20000, 0x100);
    io.kind = Attr::new(MemoryKind::Mmio, Provenance::Source);
    let mut b = fake64k().with_region(io, vec![0; 0x100]);
    b.pause().unwrap();
    let idn = b.identity().unwrap();
    let small = SnapshotOptions {
        max_total_bytes: 100,
        ..SnapshotOptions::default()
    };
    assert_eq!(
        take_snapshot(&mut b, &idn, None, &small, &NoProgress, &none()).unwrap_err(),
        SnapshotError::TooLarge {
            needed: 0x10000,
            limit: 100
        }
    );
    assert_eq!(
        take_snapshot(
            &mut b,
            &idn,
            Some(&[RegionId(9)]),
            &SnapshotOptions::default(),
            &NoProgress,
            &none()
        )
        .unwrap_err(),
        SnapshotError::UnknownRegion(RegionId(9))
    );
    assert_eq!(
        take_snapshot(
            &mut b,
            &idn,
            Some(&[]),
            &SnapshotOptions::default(),
            &NoProgress,
            &none()
        )
        .unwrap_err(),
        SnapshotError::NoRegions
    );
    // Default selection leaves I/O out; explicit selection may include it.
    assert_eq!(snap(&mut b).regions().len(), 1);
    let with_io = take_snapshot(
        &mut b,
        &idn,
        Some(&[RegionId(1)]),
        &SnapshotOptions::default(),
        &NoProgress,
        &none(),
    )
    .unwrap();
    assert_eq!(with_io.total_bytes(), 0x100);
}

#[test]
fn snapshot_reads_across_chunk_boundaries() {
    let len = SNAPSHOT_CHUNK as u64 * 3 + 7;
    let bytes: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    let mut b = FakeBackend::new(id("big"))
        .with_region(ram(0, 0x1000, len, ByteOrder::Little), bytes.clone());
    b.pause().unwrap();
    let s = snap(&mut b);
    let rs = &s.regions()[0];
    assert_eq!(rs.len(), len);
    assert!(!rs.is_empty());
    let at = 0x1000 + SNAPSHOT_CHUNK as u64 - 3;
    let mut out = [0u8; 10];
    assert!(rs.read_at(at, &mut out));
    assert_eq!(&out[..], &bytes[SNAPSHOT_CHUNK - 3..SNAPSHOT_CHUNK + 7]);
    assert_eq!(rs.byte_at(0x1000 + len - 1), Some(bytes[len as usize - 1]));
    assert_eq!(rs.byte_at(0x1000 + len), None);
    assert_eq!(rs.byte_at(0xfff), None);
    assert!(rs.largest_reply() > 0);
    assert!(!rs.short_reply_ends().is_empty());
}

#[test]
fn snapshot_records_frame_only_when_reported() {
    let mut b = fake64k();
    b.advance_frames(5);
    b.pause().unwrap();
    assert_eq!(
        snap(&mut b).frame(),
        Some(FrameCount {
            value: 5,
            basis: FrameBasis::Reported,
            epoch: 0,
        })
    );
    let mut quiet = fake64k().with_frame_reporting(false);
    quiet.pause().unwrap();
    assert_eq!(snap(&mut quiet).frame(), None);
}

#[test]
fn paused_snapshots_are_identical_running_reads_tear() {
    let counter = FrameCounter {
        address: 0x100,
        width: 2,
        order: ByteOrder::Little,
    };
    let mut b = fake64k().with_counter(counter).with_torn_reads(true);
    b.set_bytes(0x100, &[0xff, 0x00]);
    let region = b.regions()[0].clone();
    // Running: one reply of 0x22 bytes; a frame passes after its first half,
    // so the low byte is read before the carry and the high byte after it.
    let read = read_range(
        &mut b,
        &region,
        0xf0,
        0x22,
        &ReadOptions::default(),
        &NoProgress,
        &none(),
    )
    .unwrap();
    let seen = u16::from_le_bytes([read.bytes[0x10], read.bytes[0x11]]);
    assert_eq!(
        seen, 0x01ff,
        "neither the old 0x00ff nor the new 0x0100: torn"
    );
    // Paused: two snapshots agree exactly.
    b.pause().unwrap();
    assert_eq!(snap(&mut b), snap(&mut b));
}

#[test]
fn comparability_requires_same_content_and_regions() {
    let mut a = fake64k();
    a.pause().unwrap();
    let mut other = FakeBackend::new(id("other"))
        .with_region(ram(0, 0, 0x10000, ByteOrder::Little), vec![0; 0x10000]);
    other.pause().unwrap();
    let mut shorter = FakeBackend::new(id("game"))
        .with_region(ram(0, 0, 0x8000, ByteOrder::Little), vec![0; 0x8000]);
    shorter.pause().unwrap();
    let s = snap(&mut a);
    assert!(s.is_comparable_with(&snap(&mut a)));
    assert!(!s.is_comparable_with(&snap(&mut other)));
    assert!(!s.is_comparable_with(&snap(&mut shorter)));
}

// ---------- scans ----------

fn spec(t: ValueType) -> ScanSpec {
    ScanSpec::new(t)
}

#[test]
fn unknown_scan_counts_aligned_slots() {
    let mut b = fake64k();
    b.pause().unwrap();
    let s = snap(&mut b);
    let n = |sp: ScanSpec| {
        initial_scan(&s, &sp, &InitialScan::Unknown, &limits(), &none())
            .unwrap()
            .len()
    };
    assert_eq!(n(spec(ValueType::U8)), 0x10000);
    assert_eq!(n(spec(ValueType::U16)), 0x8000);
    assert_eq!(n(spec(ValueType::U32)), 0x4000);
    assert_eq!(
        n(ScanSpec {
            alignment: Some(1),
            ..spec(ValueType::U16)
        }),
        0xffff
    );
    assert_eq!(n(spec(ValueType::F64)), 0x2000);
    assert_eq!(
        initial_scan(
            &s,
            &ScanSpec {
                alignment: Some(0),
                ..spec(ValueType::U8)
            },
            &InitialScan::Unknown,
            &limits(),
            &none()
        ),
        Err(ScanError::InvalidAlignment(0))
    );
}

#[test]
fn exact_scan_and_byte_order() {
    let mut b = fake64k();
    b.set_bytes(0x100, &[0x34, 0x12]);
    b.set_bytes(0x200, &[0x12, 0x34]);
    b.pause().unwrap();
    let s = snap(&mut b);
    let le = initial_scan(
        &s,
        &spec(ValueType::U16),
        &InitialScan::Exact(Value::U16(0x1234)),
        &limits(),
        &none(),
    )
    .unwrap();
    assert_eq!(addrs(&le), [0x100]);
    let be = ScanSpec {
        byte_order: Some(ByteOrder::Big),
        ..spec(ValueType::U16)
    };
    let be = initial_scan(
        &s,
        &be,
        &InitialScan::Exact(Value::U16(0x1234)),
        &limits(),
        &none(),
    )
    .unwrap();
    assert_eq!(addrs(&be), [0x200]);
    assert_eq!(be.spec().byte_order, Some(ByteOrder::Big));
    assert_eq!(be.identity(), s.identity());
    assert_eq!(be.counts(), vec![(RegionId(0), 1)]);
}

#[test]
fn multi_byte_scan_of_unknown_order_region_needs_a_choice() {
    let mut r = ram(0, 0, 0x100, ByteOrder::Unknown);
    r.byte_order.provenance = Provenance::NotReported;
    let mut b = FakeBackend::new(id("g")).with_region(r, vec![0; 0x100]);
    b.pause().unwrap();
    let s = snap(&mut b);
    assert_eq!(
        initial_scan(
            &s,
            &spec(ValueType::U16),
            &InitialScan::Unknown,
            &limits(),
            &none()
        ),
        Err(ScanError::ByteOrderRequired(RegionId(0)))
    );
    // Single bytes need no order; a stated order is accepted.
    assert!(
        initial_scan(
            &s,
            &spec(ValueType::U8),
            &InitialScan::Unknown,
            &limits(),
            &none()
        )
        .is_ok()
    );
    let chosen = ScanSpec {
        byte_order: Some(ByteOrder::Little),
        ..spec(ValueType::U16)
    };
    assert!(initial_scan(&s, &chosen, &InitialScan::Unknown, &limits(), &none()).is_ok());
}

#[test]
fn mode_and_value_checks() {
    let mut b = fake64k();
    b.pause().unwrap();
    let s = snap(&mut b);
    let u8s = spec(ValueType::U8);
    let f32s = spec(ValueType::F32);
    let go = |sp: &ScanSpec, m: InitialScan| {
        initial_scan(&s, sp, &m, &limits(), &none()).map(|c| c.len())
    };
    assert_eq!(
        go(&u8s, InitialScan::Exact(Value::U16(1))),
        Err(ScanError::TypeMismatch {
            expected: ValueType::U8,
            found: ValueType::U16
        })
    );
    assert_eq!(
        go(&u8s, InitialScan::FloatRange { min: 0.0, max: 1.0 }),
        Err(ScanError::ModeNotForType(ValueType::U8))
    );
    assert_eq!(
        go(&f32s, InitialScan::FloatRange { min: 2.0, max: 1.0 }),
        Err(ScanError::InvalidFloatBounds)
    );
    assert_eq!(
        go(
            &f32s,
            InitialScan::FloatRange {
                min: f64::NAN,
                max: 1.0
            }
        ),
        Err(ScanError::InvalidFloatBounds)
    );
    assert_eq!(
        go(
            &f32s,
            InitialScan::FloatTolerance {
                target: 1.0,
                tolerance: -0.1
            }
        ),
        Err(ScanError::InvalidFloatBounds)
    );
    assert_eq!(
        go(
            &f32s,
            InitialScan::FloatTolerance {
                target: f64::INFINITY,
                tolerance: 0.1
            }
        ),
        Err(ScanError::InvalidFloatBounds)
    );
    assert_eq!(
        go(&f32s, InitialScan::FloatBitwise(Value::F64(1.0))),
        Err(ScanError::TypeMismatch {
            expected: ValueType::F32,
            found: ValueType::F64
        })
    );
    assert_eq!(
        go(&u8s, InitialScan::FloatBitwise(Value::U8(1))),
        Err(ScanError::ModeNotForType(ValueType::U8))
    );
}

#[test]
fn float_modes() {
    let mut b = fake64k();
    b.set_bytes(0x10, &1.5f32.to_le_bytes());
    b.set_bytes(0x20, &1.52f32.to_le_bytes());
    b.set_bytes(0x30, &f32::NAN.to_le_bytes());
    b.set_bytes(0x40, &(-0.0f32).to_le_bytes());
    b.pause().unwrap();
    let s = snap(&mut b);
    let f = spec(ValueType::F32);
    let go = |m: InitialScan| addrs(&initial_scan(&s, &f, &m, &limits(), &none()).unwrap());
    assert_eq!(go(InitialScan::Exact(Value::F32(1.5))), [0x10]);
    assert_eq!(
        go(InitialScan::FloatTolerance {
            target: 1.51,
            tolerance: 0.011
        }),
        [0x10, 0x20]
    );
    assert_eq!(
        go(InitialScan::FloatRange {
            min: 1.51,
            max: 1.6
        }),
        [0x20]
    );
    // NaN matches only bitwise; -0.0 and +0.0 differ bitwise but are equal numerically.
    assert_eq!(
        go(InitialScan::Exact(Value::F32(f32::NAN))),
        Vec::<u64>::new()
    );
    assert_eq!(go(InitialScan::FloatBitwise(Value::F32(f32::NAN))), [0x30]);
    assert_eq!(go(InitialScan::FloatBitwise(Value::F32(-0.0))), [0x40]);
    let zero_num = go(InitialScan::Exact(Value::F32(0.0)));
    assert!(zero_num.contains(&0x40) && zero_num.contains(&0x0));
}

#[test]
fn narrowing_modes_on_integers() {
    let mut b = fake64k();
    // 0x10 goes up by 1, 0x11 down by 2, 0x12 wraps 0 -> 255, 0x13 stays.
    b.set_bytes(0x10, &[5, 9, 0, 7]);
    b.pause().unwrap();
    let s1 = snap(&mut b);
    b.set_bytes(0x10, &[6, 7, 255, 7]);
    let s2 = snap(&mut b);
    let u8s = spec(ValueType::U8);
    let all = initial_scan(&s1, &u8s, &InitialScan::Unknown, &limits(), &none()).unwrap();
    let go = |m: Narrow| addrs(&narrow(&all, &s1, &s2, &m, &limits(), &none()).unwrap());
    assert_eq!(go(Narrow::Changed), [0x10, 0x11, 0x12]);
    assert_eq!(go(Narrow::Unchanged).len(), 0x10000 - 3);
    assert_eq!(go(Narrow::Increased), [0x10, 0x12]);
    assert_eq!(go(Narrow::Decreased), [0x11]);
    assert_eq!(go(Narrow::IncreasedBy(Value::U8(1))), [0x10]);
    assert_eq!(go(Narrow::DecreasedBy(Value::U8(2))), [0x11]);
    // No wrap-around: 0 -> 255 is not "decreased by 1".
    assert_eq!(go(Narrow::DecreasedBy(Value::U8(1))), Vec::<u64>::new());
    assert_eq!(go(Narrow::Exact(Value::U8(7))), [0x11, 0x13]);
    assert_eq!(
        narrow(
            &all,
            &s1,
            &s2,
            &Narrow::IncreasedBy(Value::I8(1)),
            &limits(),
            &none()
        )
        .unwrap_err(),
        ScanError::TypeMismatch {
            expected: ValueType::U8,
            found: ValueType::I8
        }
    );
    assert_eq!(
        narrow(
            &all,
            &s1,
            &s2,
            &Narrow::FloatRange { min: 0.0, max: 1.0 },
            &limits(),
            &none()
        )
        .unwrap_err(),
        ScanError::ModeNotForType(ValueType::U8)
    );
}

#[test]
fn narrowing_modes_on_floats() {
    let mut b = fake64k();
    b.set_bytes(0x10, &1.0f32.to_le_bytes());
    b.set_bytes(0x14, &f32::NAN.to_le_bytes());
    b.pause().unwrap();
    let s1 = snap(&mut b);
    b.set_bytes(0x10, &2.5f32.to_le_bytes());
    let s2 = snap(&mut b);
    let f = spec(ValueType::F32);
    let all = initial_scan(&s1, &f, &InitialScan::Unknown, &limits(), &none()).unwrap();
    let go = |m: Narrow| addrs(&narrow(&all, &s1, &s2, &m, &limits(), &none()).unwrap());
    assert_eq!(go(Narrow::Increased), [0x10]);
    assert_eq!(go(Narrow::Changed), [0x10]);
    assert!(
        go(Narrow::Unchanged).contains(&0x14),
        "NaN that stays NaN is unchanged"
    );
    assert_eq!(go(Narrow::Decreased), Vec::<u64>::new());
    assert_eq!(go(Narrow::FloatRange { min: 2.0, max: 3.0 }), [0x10]);
    assert_eq!(
        go(Narrow::FloatTolerance {
            target: 2.4,
            tolerance: 0.2
        }),
        [0x10]
    );
    assert_eq!(go(Narrow::FloatBitwise(Value::F32(f32::NAN))), [0x14]);
    assert_eq!(go(Narrow::Exact(Value::F32(2.5))), [0x10]);
    assert_eq!(
        narrow(
            &all,
            &s1,
            &s2,
            &Narrow::IncreasedBy(Value::F32(1.0)),
            &limits(),
            &none()
        )
        .unwrap_err(),
        ScanError::ModeNotForType(ValueType::F32)
    );
    for bad in [
        Narrow::FloatRange { min: 3.0, max: 2.0 },
        Narrow::FloatTolerance {
            target: 1.0,
            tolerance: f64::NAN,
        },
    ] {
        assert_eq!(
            narrow(&all, &s1, &s2, &bad, &limits(), &none()).unwrap_err(),
            ScanError::InvalidFloatBounds
        );
    }
    assert_eq!(
        narrow(
            &all,
            &s1,
            &s2,
            &Narrow::FloatBitwise(Value::U32(0)),
            &limits(),
            &none()
        )
        .unwrap_err(),
        ScanError::TypeMismatch {
            expected: ValueType::F32,
            found: ValueType::U32
        }
    );
}

#[test]
fn signed_and_wide_comparisons() {
    let mut b = fake64k();
    b.set_bytes(0x0, &(-3i32).to_le_bytes());
    b.set_bytes(0x8, &u64::MAX.to_le_bytes());
    b.pause().unwrap();
    let s1 = snap(&mut b);
    b.set_bytes(0x0, &(2i32).to_le_bytes());
    b.set_bytes(0x8, &(u64::MAX - 10).to_le_bytes());
    let s2 = snap(&mut b);
    let i = initial_scan(
        &s1,
        &spec(ValueType::I32),
        &InitialScan::Unknown,
        &limits(),
        &none(),
    )
    .unwrap();
    assert_eq!(
        addrs(
            &narrow(
                &i,
                &s1,
                &s2,
                &Narrow::IncreasedBy(Value::I32(5)),
                &limits(),
                &none()
            )
            .unwrap()
        ),
        [0]
    );
    let u = initial_scan(
        &s1,
        &spec(ValueType::U64),
        &InitialScan::Exact(Value::U64(u64::MAX)),
        &limits(),
        &none(),
    )
    .unwrap();
    assert_eq!(
        addrs(
            &narrow(
                &u,
                &s1,
                &s2,
                &Narrow::DecreasedBy(Value::U64(10)),
                &limits(),
                &none()
            )
            .unwrap()
        ),
        [8]
    );
}

#[test]
fn narrowing_refuses_mismatched_snapshots_and_keeps_the_old_set() {
    let mut b = fake64k();
    b.pause().unwrap();
    let s1 = snap(&mut b);
    let mut other = FakeBackend::new(id("other"))
        .with_region(ram(0, 0, 0x10000, ByteOrder::Little), vec![0; 0x10000]);
    other.pause().unwrap();
    let so = snap(&mut other);
    let all = initial_scan(
        &s1,
        &spec(ValueType::U8),
        &InitialScan::Unknown,
        &limits(),
        &none(),
    )
    .unwrap();
    assert_eq!(
        narrow(&all, &s1, &so, &Narrow::Changed, &limits(), &none()).unwrap_err(),
        ScanError::NotComparable
    );
    assert_eq!(
        narrow(&all, &so, &so, &Narrow::Changed, &limits(), &none()).unwrap_err(),
        ScanError::NotComparable
    );
    let narrowed = narrow(&all, &s1, &s1, &Narrow::Changed, &limits(), &none()).unwrap();
    assert!(narrowed.is_empty());
    // The earlier set is untouched: a free undo.
    assert_eq!(all.len(), 0x10000);
}

#[test]
fn bitmap_and_list_forms_agree() {
    let mut b = fake64k();
    for a in (0..0x10000u64).step_by(3) {
        b.set_bytes(a, &[1]);
    }
    b.pause().unwrap();
    let s1 = snap(&mut b);
    b.set_bytes(0x30, &[9]);
    b.set_bytes(0x9000, &[9]);
    let s2 = snap(&mut b);
    let u8s = spec(ValueType::U8);
    let as_list = CandidateLimits {
        list_threshold: usize::MAX,
        ..limits()
    };
    let as_bitmap = CandidateLimits {
        list_threshold: 0,
        ..limits()
    };
    for lim in [as_list, as_bitmap] {
        let ones =
            initial_scan(&s1, &u8s, &InitialScan::Exact(Value::U8(1)), &lim, &none()).unwrap();
        assert_eq!(ones.len(), 0x10000_u64.div_ceil(3));
        let changed = narrow(&ones, &s1, &s2, &Narrow::Changed, &lim, &none()).unwrap();
        assert_eq!(addrs(&changed), [0x30, 0x9000]);
    }
}

#[test]
fn candidate_overflow_is_an_error() {
    let mut b = fake64k();
    b.pause().unwrap();
    let s = snap(&mut b);
    let u8s = spec(ValueType::U8);
    let tiny_bitmap = CandidateLimits {
        max_bitmap_bytes: 100,
        ..limits()
    };
    assert_eq!(
        initial_scan(&s, &u8s, &InitialScan::Unknown, &tiny_bitmap, &none()).unwrap_err(),
        ScanError::Candidates(CandidateError::Overflow {
            needed: 0x2000,
            limit: 100
        })
    );
    let tiny_list = CandidateLimits {
        list_threshold: usize::MAX,
        max_list_len: 10,
        ..limits()
    };
    assert_eq!(
        initial_scan(&s, &u8s, &InitialScan::Unknown, &tiny_list, &none()).unwrap_err(),
        ScanError::Candidates(CandidateError::Overflow {
            needed: 0x10000,
            limit: 10
        })
    );
}

#[test]
fn scans_honour_cancellation() {
    let mut b = fake64k();
    b.pause().unwrap();
    let s = snap(&mut b);
    let u8s = spec(ValueType::U8);
    let all = initial_scan(&s, &u8s, &InitialScan::Unknown, &limits(), &none()).unwrap();
    let c = Cancellation::new();
    c.cancel();
    assert_eq!(
        initial_scan(&s, &u8s, &InitialScan::Unknown, &limits(), &c).unwrap_err(),
        ScanError::Cancelled
    );
    assert_eq!(
        narrow(&all, &s, &s, &Narrow::Unchanged, &limits(), &c).unwrap_err(),
        ScanError::Cancelled
    );
    let list = narrow(&all, &s, &s, &Narrow::Changed, &limits(), &none()).unwrap();
    assert_eq!(
        narrow(&list, &s, &s, &Narrow::Changed, &limits(), &c).map(|s| s.len()),
        Ok(0),
        "empty list has nothing to cancel"
    );
    let small = initial_scan(
        &s,
        &u8s,
        &InitialScan::Exact(Value::U8(0)),
        &CandidateLimits {
            list_threshold: usize::MAX,
            ..limits()
        },
        &none(),
    )
    .unwrap();
    assert_eq!(
        narrow(&small, &s, &s, &Narrow::Unchanged, &limits(), &c).unwrap_err(),
        ScanError::Cancelled
    );
}

// ---------- A/A/B differential ----------

/// A timer that ticks every frame (noise) and a lives byte the "action" changes.
fn aab_fake() -> FakeBackend {
    fake64k().with_counter(FrameCounter {
        address: 0x5c78,
        width: 1,
        order: ByteOrder::Little,
    })
}

fn aab_snaps(b: &mut FakeBackend, gap_a: u64, gap_b: u64) -> (Snapshot, Snapshot, Snapshot) {
    b.set_bytes(0x8000, &[3]);
    b.pause().unwrap();
    let a1 = snap(b);
    b.advance_frames(gap_a);
    let a2 = snap(b);
    b.advance_frames(gap_b);
    b.set_bytes(0x8000, &[2]); // a life lost
    let bb = snap(b);
    (a1, a2, bb)
}

#[test]
fn differential_removes_noise_and_finds_the_action() {
    let mut b = aab_fake();
    let (a1, a2, bb) = aab_snaps(&mut b, 4, 4);
    let r = differential(
        AabSnapshots {
            a1: &a1,
            a2: &a2,
            b: &bb,
            stated: None,
        },
        &spec(ValueType::U8),
        &Narrow::DecreasedBy(Value::U8(1)),
        &limits(),
        &none(),
    )
    .unwrap();
    assert_eq!(addrs(&r.candidates), [0x8000]);
    assert_eq!(
        r.noise_excluded, 1,
        "the frame timer changed with no action"
    );
    assert_eq!(r.after_noise, 0x10000 - 1);
    assert_eq!(r.frames_per_interval, 4);
    assert_eq!(r.interval_evidence, IntervalEvidence::Verified);
    assert_eq!(r.interval_evidence.label(), "verified");
}

#[test]
fn frame_counts_from_different_epochs_are_not_compared() {
    let mut b = aab_fake();
    b.set_bytes(0x8000, &[3]);
    b.pause().unwrap();
    let a1 = snap(&mut b);
    b.advance_frames(2);
    let a2 = snap(&mut b);
    b.advance_frames(2);
    b.set_frame_epoch(1);
    b.set_bytes(0x8000, &[2]);
    let bb = snap(&mut b);
    let run = |stated| {
        differential(
            AabSnapshots {
                a1: &a1,
                a2: &a2,
                b: &bb,
                stated,
            },
            &spec(ValueType::U8),
            &Narrow::Decreased,
            &limits(),
            &none(),
        )
    };
    assert_eq!(
        run(None).unwrap_err(),
        DifferentialError::FrameIntervalsUnknown
    );
    let stated = run(Some(FrameIntervals {
        a1_to_a2: 2,
        a2_to_b: 2,
    }))
    .unwrap();
    assert_eq!(stated.interval_evidence, IntervalEvidence::StatedUnverified);
}

#[test]
fn counted_unverified_frames_give_stated_unverified_intervals() {
    let mut b = aab_fake().with_frame_basis(FrameBasis::CountedUnverified);
    let (a1, a2, bb) = aab_snaps(&mut b, 2, 2);
    let r = differential(
        AabSnapshots {
            a1: &a1,
            a2: &a2,
            b: &bb,
            stated: None,
        },
        &spec(ValueType::U8),
        &Narrow::Decreased,
        &limits(),
        &none(),
    )
    .unwrap();
    assert_eq!(r.interval_evidence, IntervalEvidence::StatedUnverified);
    assert_eq!(r.interval_evidence.label(), "stated, unverified");
    let mut v = aab_fake().with_frame_basis(FrameBasis::CountedVerified);
    let (a1, a2, bb) = aab_snaps(&mut v, 2, 2);
    let r = differential(
        AabSnapshots {
            a1: &a1,
            a2: &a2,
            b: &bb,
            stated: None,
        },
        &spec(ValueType::U8),
        &Narrow::Decreased,
        &limits(),
        &none(),
    )
    .unwrap();
    assert_eq!(r.interval_evidence, IntervalEvidence::Verified);
}

#[test]
fn differential_refuses_unequal_or_unknown_intervals() {
    let u8s = spec(ValueType::U8);
    let act = Narrow::Changed;
    let run = |a1: &Snapshot, a2: &Snapshot, b: &Snapshot, stated| {
        differential(
            AabSnapshots { a1, a2, b, stated },
            &u8s,
            &act,
            &limits(),
            &none(),
        )
        .map(|r| r.frames_per_interval)
    };
    let mut b = aab_fake();
    let (a1, a2, bb) = aab_snaps(&mut b, 3, 5);
    assert_eq!(
        run(&a1, &a2, &bb, None),
        Err(DifferentialError::FrameIntervalMismatch(FrameIntervals {
            a1_to_a2: 3,
            a2_to_b: 5
        }))
    );
    let stated = FrameIntervals {
        a1_to_a2: 4,
        a2_to_b: 4,
    };
    assert_eq!(
        run(&a1, &a2, &bb, Some(stated)),
        Err(DifferentialError::StatedIntervalsDisagree {
            measured: FrameIntervals {
                a1_to_a2: 3,
                a2_to_b: 5
            },
            stated
        })
    );
    let mut z = aab_fake();
    let (a1, a2, bb) = aab_snaps(&mut z, 0, 0);
    assert_eq!(
        run(&a1, &a2, &bb, None),
        Err(DifferentialError::FrameIntervalZero)
    );
    // Out of order: snapshots passed in reverse.
    let mut later = aab_fake();
    let (l1, l2, lb) = aab_snaps(&mut later, 2, 2);
    assert_eq!(
        run(&lb, &l2, &l1, None),
        Err(DifferentialError::FramesOutOfOrder { a1: 4, a2: 2, b: 0 })
    );
}

#[test]
fn differential_without_frame_counts_needs_stated_intervals() {
    let u8s = spec(ValueType::U8);
    let mut b = aab_fake().with_frame_reporting(false);
    let (a1, a2, bb) = aab_snaps(&mut b, 2, 2);
    let run = |stated| {
        differential(
            AabSnapshots {
                a1: &a1,
                a2: &a2,
                b: &bb,
                stated,
            },
            &u8s,
            &Narrow::Decreased,
            &limits(),
            &none(),
        )
    };
    assert_eq!(
        run(None).unwrap_err(),
        DifferentialError::FrameIntervalsUnknown
    );
    let ok = run(Some(FrameIntervals {
        a1_to_a2: 2,
        a2_to_b: 2,
    }))
    .unwrap();
    assert_eq!(ok.interval_evidence, IntervalEvidence::StatedUnverified);
    assert_eq!(addrs(&ok.candidates), [0x8000]);
    assert_eq!(
        run(Some(FrameIntervals {
            a1_to_a2: 2,
            a2_to_b: 3
        }))
        .unwrap_err(),
        DifferentialError::FrameIntervalMismatch(FrameIntervals {
            a1_to_a2: 2,
            a2_to_b: 3
        })
    );
    // A scan error passes through.
    let bad = differential(
        AabSnapshots {
            a1: &a1,
            a2: &a2,
            b: &bb,
            stated: Some(FrameIntervals {
                a1_to_a2: 2,
                a2_to_b: 2,
            }),
        },
        &ScanSpec {
            alignment: Some(0),
            ..u8s
        },
        &Narrow::Changed,
        &limits(),
        &none(),
    );
    assert_eq!(
        bad.unwrap_err(),
        DifferentialError::Scan(ScanError::InvalidAlignment(0))
    );
}

// ---------- banks ----------

#[test]
fn bank_switching_shows_as_change_and_blocks_export() {
    let mut window = Region::unknown(RegionId(1), 0x10000, 0x100);
    window.kind = Attr::new(MemoryKind::Ram, Provenance::Source);
    window.bank = Attr::new(
        BankIdentity::Banked {
            selector_known: false,
            bank: None,
        },
        Provenance::Source,
    );
    let mut b = fake64k()
        .with_region(window, vec![0; 0x100])
        .with_bank_window(BankWindow {
            region: RegionId(1),
            banks: vec![vec![0x11; 0x100], vec![0x22; 0x100]],
            selected: 0,
            switch_every: 1,
        });
    b.pause().unwrap();
    let s1 = snap(&mut b);
    b.advance_frames(1);
    let s2 = snap(&mut b);
    let all = initial_scan(
        &s1,
        &spec(ValueType::U8),
        &InitialScan::Unknown,
        &limits(),
        &none(),
    )
    .unwrap();
    let changed = narrow(&all, &s1, &s2, &Narrow::Changed, &limits(), &none()).unwrap();
    assert_eq!(changed.len(), 0x100);
    assert!(changed.iter().all(|c| c.region == RegionId(1)));
    assert_eq!(
        s2.region(RegionId(1)).unwrap().region().exportability(),
        Exportability::BankUnknown
    );
    let ranked = rank(&changed, &s2, &RankHints::default(), 1);
    assert!(ranked[0].reasons.contains(&RankReason::BankUnknown));
}

// ---------- ranking ----------

#[test]
fn ranking_is_deterministic_and_rule_based() {
    let mut rom = Region::unknown(RegionId(1), 0x20000, 0x10);
    rom.kind = Attr::new(MemoryKind::Rom, Provenance::Source);
    let mut b = fake64k().with_region(rom, vec![5; 0x10]);
    b.set_bytes(0x40, &[5]);
    b.set_bytes(0x30, &[5]);
    b.set_bytes(0x50, &[200]);
    b.pause().unwrap();
    let s = snap(&mut b);
    let idn = b.identity().unwrap();
    let s_all = take_snapshot(
        &mut b,
        &idn,
        Some(&[RegionId(0), RegionId(1)]),
        &SnapshotOptions::default(),
        &NoProgress,
        &none(),
    )
    .unwrap();
    let set = initial_scan(
        &s_all,
        &spec(ValueType::U8),
        &InitialScan::Unknown,
        &limits(),
        &none(),
    )
    .unwrap();
    let hints = RankHints {
        plausible_range: Some((1, 99)),
    };
    let ranked = rank(&set, &s_all, &hints, 2);
    let top: Vec<u64> = ranked.iter().map(|r| r.candidate.address).collect();
    // RAM + plausible (score 3) by ascending address, ahead of everything else.
    assert_eq!(top, [0x30, 0x40]);
    assert_eq!(ranked[0].score, 3);
    assert_eq!(ranked[0].value, Some(Value::U8(5)));
    assert_eq!(
        ranked[0].reasons,
        [RankReason::InPlausibleRange, RankReason::InRam]
    );
    let again = rank(&set, &s_all, &hints, 2);
    assert_eq!(ranked, again);
    let everything = rank(&set, &s_all, &hints, usize::MAX);
    let last = everything.last().unwrap();
    assert_eq!(last.candidate.region, RegionId(1));
    assert!(last.reasons.contains(&RankReason::InRom));
    let out = everything
        .iter()
        .find(|r| r.candidate.address == 0x50)
        .unwrap();
    assert!(out.reasons.contains(&RankReason::OutsidePlausibleRange));
    // Without hints, only memory kind counts.
    let plain = rank(&set, &s, &RankHints::default(), 1);
    assert_eq!(plain[0].reasons, [RankReason::InRam]);
}
