use super::*;
use crate::cheat_finder::cheat_store::{KIND_SET_ONCE, Op};
use crate::patch_manager::{merge_managed_pnach_cheats, parse_pnach_document};

fn cheat() -> SavedCheat {
    SavedCheat {
        id: "0123456789abcdef0123456789abcdef".into(),
        name: "Grip never runs out".into(),
        description: String::new(),
        stage: Stage::BehaviourVerified,
        evidence: "seen".into(),
        profile: "pcsx2-standalone".into(),
        region: "main".into(),
        address: 0x0012_3456,
        ty: "u16le".into(),
        value: 0x03e8,
        kind: KIND_FREEZE.into(),
        enabled: false,
        core_sha256: String::new(),
        saved_at: 0,
        carried: None,
        also_verified: Vec::new(),
        more: Vec::new(),
    }
}

fn lines(cheat: &SavedCheat) -> Vec<String> {
    to_pnach(cheat)
        .unwrap()
        .patch_lines
        .iter()
        .map(|l| l.as_str().to_owned())
        .collect()
}

#[test]
fn a_frozen_value_becomes_an_every_frame_patch() {
    assert_eq!(lines(&cheat()), ["patch=1,EE,00123456,short,03E8"]);
    let mut byte = cheat();
    (byte.ty, byte.value) = ("u8".into(), 0x7f);
    assert_eq!(lines(&byte), ["patch=1,EE,00123456,byte,7F"]);
    let mut word = cheat();
    (word.ty, word.value) = ("u32le".into(), 0x42c8_0000);
    assert_eq!(lines(&word), ["patch=1,EE,00123456,word,42C80000"]);
}

#[test]
fn every_change_of_a_cheat_goes_together() {
    let mut several = cheat();
    several.more.push(Op {
        address: 0x0012_3460,
        ty: "u8".into(),
        value: 1,
    });
    assert_eq!(
        lines(&several),
        [
            "patch=1,EE,00123456,short,03E8",
            "patch=1,EE,00123460,byte,01"
        ]
    );
}

#[test]
fn the_existing_pnach_support_takes_it() {
    let document = parse_pnach_document(b"gametitle=Test\n").unwrap();
    let merged = merge_managed_pnach_cheats(&document, &[to_pnach(&cheat()).unwrap()]).unwrap();
    let text = String::from_utf8(merged).unwrap();
    assert!(text.contains("patch=1,EE,00123456,short,03E8"), "{text}");
    assert!(text.starts_with("gametitle=Test\n"));
}

#[test]
fn what_would_not_work_in_normal_play_is_refused_in_words() {
    let mut once = cheat();
    once.kind = KIND_SET_ONCE.into();
    assert!(to_pnach(&once).unwrap_err().contains("frozen"));
    let mut unseen = cheat();
    unseen.stage = Stage::WriteTested;
    assert!(to_pnach(&unseen).unwrap_err().contains("seen working"));
    let mut outside = cheat();
    outside.address = 0x01ff_ffff;
    assert!(to_pnach(&outside).unwrap_err().contains("outside"));
    let mut big = cheat();
    big.ty = "u16be".into();
    assert!(to_pnach(&big).unwrap_err().contains("little-endian"));
    let mut wide = cheat();
    (wide.ty, wide.value) = ("u8".into(), 0x100);
    assert!(to_pnach(&wide).unwrap_err().contains("does not fit"));
    // A change in `more` is judged the same way.
    let mut second = cheat();
    second.more.push(Op {
        address: 0x0200_0000,
        ty: "u8".into(),
        value: 0,
    });
    assert!(to_pnach(&second).is_err());
}
