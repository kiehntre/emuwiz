use super::*;

const SESSION: &str = "session-0123456789abcdef";

fn identity() -> SessionIdentity {
    SessionIdentity {
        session: SESSION.into(),
        basename: "meteor".into(),
        crc32: 0x5f82_7fbc,
    }
}

fn canary() -> Canary {
    Canary {
        address: 0x0000,
        bytes: vec![0xf3, 0xaf, 0x11, 0xff],
    }
}

fn request(address: u32, value: Value, kind: WriteKind) -> WriteRequest {
    WriteRequest {
        session: SESSION.into(),
        address,
        value,
        kind,
    }
}

fn gate<'a>(lock: &'a WriteLock, active: &'a [ActiveEntry], paused: bool) -> WriteGate<'a> {
    WriteGate {
        session: SESSION,
        profile_id: "spectrum-48k-fuse",
        byte_order: Some(Order::Little),
        lock,
        active,
        pause_confirmed: paused,
    }
}

fn status(paused: bool) -> Status {
    Status::Content(ContentStatus {
        paused,
        system: "zx_spectrum".into(),
        basename: "meteor".into(),
        crc32: 0x5f82_7fbc,
    })
}

fn good_replies(address: u32, before: Vec<u8>, written: Vec<u8>) -> BatchReplies {
    BatchReplies {
        status_before: status(true),
        canary: MemoryReply::Bytes {
            address: 0,
            bytes: canary().bytes,
        },
        pre_read: MemoryReply::Bytes {
            address,
            bytes: before,
        },
        write: WriteReply::Written {
            address,
            count: written.len() as u32,
        },
        read_back: MemoryReply::Bytes {
            address,
            bytes: written,
        },
        status_after: status(true),
    }
}

#[test]
fn the_write_command_is_exactly_these_bytes() {
    assert_eq!(render_write(0x5c78, &[0x03]), "WRITE_CORE_MEMORY 5c78 03\n");
    assert_eq!(
        render_write(0xfffe, &[0x0a, 0xff]),
        "WRITE_CORE_MEMORY fffe 0a ff\n"
    );
    assert_eq!(render_write(0, &[0]), "WRITE_CORE_MEMORY 0 00\n");
    let line = render_write(0x4000, &[1, 2]);
    assert!(!line.contains('\r') && !line.contains("  ") && line.ends_with(" 02\n"));
}

#[test]
fn values_render_in_their_byte_order() {
    assert_eq!(Value::U8(7).bytes(), [7]);
    let le = Value::U16 {
        value: 0x1234,
        order: Order::Little,
    };
    let be = Value::U16 {
        value: 0x1234,
        order: Order::Big,
    };
    assert_eq!(le.bytes(), [0x34, 0x12]);
    assert_eq!(be.bytes(), [0x12, 0x34]);
    assert_eq!(le.width(), 2);
    assert_eq!(
        Value::from_bytes(ValueType::U16(Order::Little), &[0x34, 0x12]),
        Some(le)
    );
    assert_eq!(Value::from_bytes(ValueType::U8, &[1, 2]), None);
    assert_eq!(Order::from_memscan(ByteOrder::Unknown), None);
}

#[test]
fn typed_values_are_digits_only_and_in_range() {
    assert_eq!(parse_value(" 3 ", ValueType::U8), Ok(Value::U8(3)));
    assert_eq!(parse_value("255", ValueType::U8), Ok(Value::U8(255)));
    assert_eq!(
        parse_value("65535", ValueType::U16(Order::Big)),
        Ok(Value::U16 {
            value: 65535,
            order: Order::Big
        })
    );
    for bad in [
        "", " ", "256", "-1", "+1", "0x10", "1e2", "1.0", "1 2", "3a", "１", "99999999",
    ] {
        assert!(parse_value(bad, ValueType::U8).is_err(), "{bad:?}");
    }
    assert!(parse_value("65536", ValueType::U16(Order::Little)).is_err());
}

#[test]
fn write_replies_are_parsed_strictly() {
    assert_eq!(
        parse_write("WRITE_CORE_MEMORY 5c78 1"),
        Parsed::Reply(WriteReply::Written {
            address: 0x5c78,
            count: 1
        })
    );
    assert_eq!(
        parse_write("WRITE_CORE_MEMORY 0 -1 descriptor data is readonly"),
        Parsed::Reply(WriteReply::Refused {
            address: 0,
            message: "descriptor data is readonly".into()
        })
    );
    assert_eq!(parse_write("READ_CORE_MEMORY 0 00"), Parsed::NotThisReply);
    for bad in [
        "WRITE_CORE_MEMORY 5C78 1",
        "WRITE_CORE_MEMORY 05c78 1",
        "WRITE_CORE_MEMORY 5c78",
        "WRITE_CORE_MEMORY 5c78 01",
        "WRITE_CORE_MEMORY 5c78 1 ",
        "WRITE_CORE_MEMORY 5c78  1",
        "WRITE_CORE_MEMORY 5c78 -1 ",
        "WRITE_CORE_MEMORY 5c78 x",
        "WRITE_CORE_MEMORY 123456789 1",
    ] {
        assert!(matches!(parse_write(bad), Parsed::Malformed(_)), "{bad:?}");
    }
}

#[test]
fn spans_are_half_open() {
    let ram = write_allowlist("spectrum-48k-fuse")[0];
    assert!(ram.contains(&Span::of(0x4000, 1)));
    assert!(ram.contains(&Span::of(0xffff, 1)));
    assert!(!ram.contains(&Span::of(0xffff, 2)));
    assert!(!ram.contains(&Span::of(0x3fff, 1)));
    assert!(!ram.contains(&Span::of(0x3fff, 2)));
    assert!(Span::of(0x5000, 2).overlaps(&Span::of(0x5001, 1)));
    assert!(!Span::of(0x5000, 2).overlaps(&Span::of(0x5002, 1)));
    assert!(!Span::of(0x5000, 2).overlaps(&Span::of(0x4fff, 1)));
}

#[test]
fn only_measured_profiles_write_and_only_into_their_ram() {
    assert!(profile_may_write("spectrum-48k-fuse"));
    for id in [
        "spectrum-128k-fuse",
        "game-boy-gambatte",
        "game-boy-mgba",
        "amiga-puae",
        "atari-st-hatari",
        "unknown",
    ] {
        assert!(!profile_may_write(id), "{id}");
    }
    assert!(write_allowlist("spectrum-128k-fuse").is_empty());
    assert_eq!(write_allowlist("game-boy-gambatte")[0].start, 0xc000);
    assert_eq!(write_allowlist("game-boy-gambatte")[0].end, 0xd000);
    let lock = WriteLock::Open;
    let g = WriteGate {
        profile_id: "game-boy-gambatte",
        ..gate(&lock, &[], true)
    };
    assert!(
        g.check(&request(0xc000, Value::U8(1), WriteKind::SetOnce))
            .is_err()
    );
}

#[test]
fn the_gate_refuses_everything_r2_lists() {
    let open = WriteLock::Open;
    let g = gate(&open, &[], true);
    let ok = request(0x5c78, Value::U8(3), WriteKind::SetOnce);
    assert_eq!(g.check(&ok), Ok(Span::of(0x5c78, 1)));
    // Another session.
    let mut other = ok.clone();
    other.session = "session-ffffffffffffffff".into();
    assert!(g.check(&other).is_err());
    // ROM.
    assert!(
        g.check(&request(0x0000, Value::U8(3), WriteKind::SetOnce))
            .is_err()
    );
    // Across the end of RAM.
    let wide = Value::U16 {
        value: 1,
        order: Order::Little,
    };
    assert!(g.check(&request(0xffff, wide, WriteKind::SetOnce)).is_err());
    // The wrong byte order for this machine.
    let big = Value::U16 {
        value: 1,
        order: Order::Big,
    };
    assert!(g.check(&request(0x6000, big, WriteKind::SetOnce)).is_err());
    // Not paused: set-once and restore refused; a freeze tick allowed.
    let running = gate(&open, &[], false);
    assert!(running.check(&ok).is_err());
    assert!(
        running
            .check(&request(0x5c78, Value::U8(3), WriteKind::Restore))
            .is_err()
    );
    assert!(
        running
            .check(&request(0x5c78, Value::U8(3), WriteKind::FreezeTick))
            .is_ok()
    );
    // Overlap with an active entry.
    let active = [ActiveEntry {
        span: Span::of(0x5c77, 2),
    }];
    assert!(gate(&open, &active, true).check(&ok).is_err());
    // A closed lock refuses all, with its reason.
    let mut closed = WriteLock::Open;
    closed.close("read-back differed");
    closed.close("a later reason");
    let e = gate(&closed, &[], true).check(&ok).unwrap_err();
    assert!(e.0.contains("read-back differed"), "{e:?}");
}

#[test]
fn at_most_four_entries_are_held() {
    let open = WriteLock::Open;
    let active: Vec<ActiveEntry> = (0..4)
        .map(|i| ActiveEntry {
            span: Span::of(0x6000 + i * 4, 1),
        })
        .collect();
    let g = gate(&open, &active, false);
    assert!(
        g.check(&request(0x7000, Value::U8(1), WriteKind::FreezeTick))
            .is_err()
    );
}

#[test]
fn the_batch_is_one_text_in_the_designed_order() {
    let b = Batch::build(
        request(0x5c78, Value::U8(3), WriteKind::SetOnce),
        identity(),
        canary(),
    )
    .unwrap();
    assert_eq!(
        b.text,
        "GET_STATUS\nREAD_CORE_MEMORY 0 4\nREAD_CORE_MEMORY 5c78 1\n\
         WRITE_CORE_MEMORY 5c78 03\nREAD_CORE_MEMORY 5c78 1\nGET_STATUS\n"
    );
    let mut zero = identity();
    zero.crc32 = 0;
    assert!(
        Batch::build(
            request(0x5c78, Value::U8(3), WriteKind::SetOnce),
            zero,
            canary()
        )
        .is_err()
    );
}

#[test]
fn a_batch_passes_only_when_every_reply_is_exact() {
    let b = Batch::build(
        request(0x5c78, Value::U8(3), WriteKind::SetOnce),
        identity(),
        canary(),
    )
    .unwrap();
    let good = good_replies(0x5c78, vec![9], vec![3]);
    assert_eq!(
        b.verify(&good),
        Ok(BatchOk {
            before: vec![9],
            paused: true
        })
    );
    let mut cases: Vec<(&str, BatchReplies)> = Vec::new();
    let mut r = good.clone();
    r.status_before = status(false);
    cases.push(("not paused", r));
    let mut r = good.clone();
    r.status_after = Status::Contentless;
    cases.push(("no game after", r));
    let mut r = good.clone();
    if let Status::Content(c) = &mut r.status_before {
        c.crc32 = 0x5f82_7fbd;
    }
    cases.push(("other crc", r));
    let mut r = good.clone();
    if let Status::Content(c) = &mut r.status_after {
        c.basename = "other".into();
    }
    cases.push(("other game", r));
    let mut r = good.clone();
    r.canary = MemoryReply::Bytes {
        address: 0,
        bytes: vec![0xf3, 0xaf, 0x11, 0xfe],
    };
    cases.push(("canary changed", r));
    let mut r = good.clone();
    r.canary = MemoryReply::Bytes {
        address: 0,
        bytes: vec![0xf3, 0xaf],
    };
    cases.push(("canary truncated", r));
    let mut r = good.clone();
    r.pre_read = MemoryReply::Bytes {
        address: 0x5c79,
        bytes: vec![9],
    };
    cases.push(("pre-read other address", r));
    let mut r = good.clone();
    r.write = WriteReply::Written {
        address: 0x5c78,
        count: 0,
    };
    cases.push(("short write", r));
    let mut r = good.clone();
    r.write = WriteReply::Refused {
        address: 0x5c78,
        message: "descriptor data is readonly".into(),
    };
    cases.push(("write refused", r));
    let mut r = good.clone();
    r.write = WriteReply::Written {
        address: 0x5c79,
        count: 1,
    };
    cases.push(("write other address", r));
    let mut r = good.clone();
    r.read_back = MemoryReply::Bytes {
        address: 0x5c78,
        bytes: vec![4],
    };
    cases.push(("read-back differs", r));
    let mut r = good.clone();
    r.read_back = MemoryReply::Bytes {
        address: 0x5c78,
        bytes: vec![],
    };
    cases.push(("read-back truncated", r));
    let mut r = good.clone();
    r.read_back = MemoryReply::Refused {
        address: 0x5c78,
        message: "no descriptor for address".into(),
    };
    cases.push(("read-back refused", r));
    for (what, replies) in cases {
        assert!(b.verify(&replies).is_err(), "{what} passed");
    }
}

#[test]
fn a_freeze_tick_may_run_while_playing_but_must_still_read_back_exactly() {
    let b = Batch::build(
        request(0x6000, Value::U8(5), WriteKind::FreezeTick),
        identity(),
        canary(),
    )
    .unwrap();
    let mut r = good_replies(0x6000, vec![4], vec![5]);
    r.status_before = status(false);
    r.status_after = status(false);
    assert_eq!(
        b.verify(&r),
        Ok(BatchOk {
            before: vec![4],
            paused: false
        })
    );
    r.read_back = MemoryReply::Bytes {
        address: 0x6000,
        bytes: vec![4],
    };
    assert!(b.verify(&r).is_err());
}

#[test]
fn evidence_keeps_the_request_the_bytes_and_the_replies() {
    let b = Batch::build(
        request(0x5c78, Value::U8(3), WriteKind::SetOnce),
        identity(),
        canary(),
    )
    .unwrap();
    let f = SeriousFailure {
        reason: "read-back differs".into(),
    };
    let e = b.evidence("WRITE_CORE_MEMORY 5c78 1\n", &f);
    assert_eq!(e.session, SESSION);
    assert_eq!(e.command_text, b.text);
    assert_eq!(e.canary, canary());
    assert!(e.replies.contains("5c78") && e.reason == "read-back differs");
}
