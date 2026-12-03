use super::*;

const N64P: &str = "nintendo-64-parallel-n64";
const NDSP: &str = "nintendo-ds-melonds";

#[test]
fn windows_never_overlap_the_internal_offsets() {
    for p in ALL {
        let b = core_ram::BINDINGS
            .iter()
            .find(|b| b.system == p.system)
            .unwrap();
        for w in p.windows {
            assert!(
                u64::from(w.start) >= u64::from(b.system_len),
                "{}",
                p.system
            );
            assert!(u64::from(w.len) <= u64::from(b.system_len), "{}", p.system);
        }
    }
}

#[test]
fn addresses_go_both_ways() {
    // Super Mario 64 lives, measured in the Cheat Finder.
    assert_eq!(to_internal(N64P, 0x8033_B21D), 0x33_B21D);
    assert_eq!(to_internal(N64P, 0xA033_B21D), 0x33_B21D);
    assert_eq!(to_internal(N64P, 0x33_B21D), 0x33_B21D, "internal stays");
    assert_eq!(
        to_internal(N64P, 0x8080_0000),
        0x8080_0000,
        "past RDRAM: left for the machine to refuse"
    );
    assert_eq!(label(N64P, 0x33_B21D), "0x33b21d (GameShark 8033B21D)");
    assert_eq!(to_internal(NDSP, 0x0213_ABCD), 0x13_ABCD);
    assert_eq!(label(NDSP, 0x13_ABCD), "0x13abcd (Action Replay 0213ABCD)");
    assert_eq!(label(NDSP, 0x40_0000), "0x400000", "past main RAM");
    for p in ["nintendo-ds-noods", "nintendo-ds-desmume2015"] {
        assert_eq!(to_internal(p, 0x0200_0000), 0);
    }
    // Machines without published addresses are untouched.
    assert_eq!(to_internal("mega-drive-picodrive", 0xFF_0000), 0xFF_0000);
    assert_eq!(label("mega-drive-picodrive", 0xFF_0000), "0xff0000");
    assert_eq!(to_internal("spectrum-48k-fuse", 0x8000_0000), 0x8000_0000);
}

#[test]
fn n64_plain_byte_writes_are_taken_and_everything_else_refused() {
    let w = code_writes(N64P, "8033B21D 0063").unwrap();
    assert_eq!(
        w,
        vec![CodeWrite {
            offset: 0x33_B21D,
            ty: "u8",
            value: 0x63,
            line: "8033B21D 0063".into()
        }]
    );
    let two = code_writes(N64P, "8033B21D 0063\nA033B21E 0008").unwrap();
    assert_eq!(
        two.iter().map(|w| (w.offset, w.value)).collect::<Vec<_>>(),
        [(0x33_B21D, 0x63), (0x33_B21E, 8)]
    );
    for (bad, why) in [
        ("8133B21D 0880", "even address"),
        ("D033AFA1 0020\n8033B21D 0063", "condition"),
        ("D133AFA1 0020", "condition"),
        ("F1096820 2400", "enabler"),
        ("DE000400 0000", "not a plain write"),
        ("50000402 0000", "not a plain write"),
        ("80833B21 0063", "outside the 8 MiB"),
        ("8033B21D 0163", "00YY"),
        ("8033B21D 63", "not a GameShark line"),
        ("hello", "not a GameShark line"),
        ("8033B21D 0063\nD033AFA1 0020", "condition"),
    ] {
        let e = code_writes(N64P, bad).unwrap_err();
        assert!(e.contains(why), "{bad}: {e}");
    }
}

#[test]
fn ds_plain_byte_writes_are_taken_and_everything_else_refused() {
    let w = code_writes(NDSP, "2213ABCD 00000063\nD2000000 00000000").unwrap();
    assert_eq!(
        w.iter().map(|w| (w.offset, w.value)).collect::<Vec<_>>(),
        [(0x13_ABCD, 0x63)]
    );
    for (bad, why) in [
        ("0213ABCE 00000063", "aligned"),
        ("1213ABCD 00000063", "aligned"),
        ("2213ABCD 00000163", "unused value bits"),
        (
            "5213ABCC 00000063\n2213ABCD 00000063\nD2000000 00000000",
            "conditional",
        ),
        ("B213ABCC 00000000", "offset"),
        ("D2000000 00000000\n2213ABCD 00000063", "middle"),
        ("2240ABCD 00000063", "outside the 4 MiB"),
        ("2313ABCD 00000063", "outside the 4 MiB"),
        ("D2000000 00000000", "changes nothing"),
        ("", "no code lines"),
    ] {
        let e = code_writes(NDSP, bad).unwrap_err();
        assert!(e.contains(why), "{bad:?}: {e}");
    }
}

#[test]
fn machines_without_a_code_format_refuse() {
    assert!(code_writes("mega-drive-picodrive", "8033B21D 0063").is_err());
    assert!(code_writes("no-such-profile", "8033B21D 0063").is_err());
    let many = "8033B21D 0063\n".repeat(MAX_LINES + 1);
    assert!(code_writes(N64P, &many).unwrap_err().contains("more than"));
}

#[test]
fn sixteen_and_thirty_two_bit_writes_keep_the_machines_byte_order() {
    // N64 is big-endian: 81 writes YYYY high byte first, A1 the same place.
    let w = code_writes(N64P, "8133B21C 0880\nA133B220 0004").unwrap();
    assert_eq!(
        w.iter()
            .map(|w| (w.offset, w.ty, w.value, w.width()))
            .collect::<Vec<_>>(),
        [(0x33_B21C, "u16be", 0x0880, 2), (0x33_B220, "u16be", 4, 2)]
    );
    assert!(
        code_writes(N64P, "817FFFFF 0001")
            .unwrap_err()
            .contains("even")
    );
    // DS is little-endian: 0 = 32-bit, 1 = 16-bit, 2 = 8-bit, one code.
    let w = code_writes(
        NDSP,
        "0213ABCC 0001869F\n1213ABD0 000003E7\n2213ABD2 00000063\nD2000000 00000000",
    )
    .unwrap();
    assert_eq!(
        w.iter()
            .map(|w| (w.offset, w.ty, w.value))
            .collect::<Vec<_>>(),
        [
            (0x13_ABCC, "u32le", 99_999),
            (0x13_ABD0, "u16le", 999),
            (0x13_ABD2, "u8", 99)
        ]
    );
    // The last byte of main RAM is the end: a 32-bit write may end there.
    assert!(code_writes(NDSP, "023FFFFC 00000001").is_ok());
    assert!(
        code_writes(NDSP, "02400000 00000001")
            .unwrap_err()
            .contains("outside")
    );
}
