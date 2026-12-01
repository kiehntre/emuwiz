//! Sonic 3 & Knuckles (Mega Drive), the locked-on game's save slots.
//!
//! Layout: the sonicretro disassembly and RyudoSynbios' game-tools-collection
//! (facts only). The cartridge keeps its data in odd bytes; RetroArch's
//! Genesis Plus GX stores both bytes, the even ones filled with 0xFF, and
//! trims the file after the last used byte. Only that layout is accepted.
//! The block is stored twice, each copy with an integrity word and a checksum.
//! Both copies must be valid and equal; both are written.

use super::release::{Code, Release, tested};
use super::{
    Checksum, EditError, Field, FieldKind, FormatInfo, Probe, SaveFormat, Value, number, u16be,
};
use std::ops::Range;

const BLOCKS: [usize; 2] = [0x140, 0x196];
const BLOCK: usize = 0x54;
const SLOTS: usize = 8;
const SLOT: usize = 10;
const INTEGRITY: u16 = 0x4244;
const CHARACTERS: &[(u64, &str)] = &[
    (0, "Sonic and Tails"),
    (1, "Sonic"),
    (2, "Tails"),
    (3, "Knuckles"),
];

static RELEASES: [Release; 1] = [
    // The three differ only in the region letters of the locked-on game.
    tested(
        "all",
        "USA, Europe, Japan",
        Code::LockOn("GM MK-1563 -00", "GM MK-1079 -00"),
        "Sonic & Knuckles + Sonic The Hedgehog 3 (USA) (Lock-on Combination)",
    )
    .also(&[
        (
            Code::LockOn("GM MK-1563 -00", "GM MK-1079 -00"),
            "Sonic & Knuckles + Sonic The Hedgehog 3 (Europe) (Lock-on Combination)",
        ),
        (
            Code::LockOn("GM MK-1563 -00", "GM MK-1079 -00"),
            "Sonic & Knuckles + Sonic The Hedgehog 3 (Japan) (En) (Lock-on Combination)",
        ),
    ]),
];

pub(super) struct Sonic3K;

fn block(save: &[u8], copy: usize) -> [u8; BLOCK] {
    let mut out = [0; BLOCK];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = save[(BLOCKS[copy] + i) * 2 + 1];
    }
    out
}

fn put_block(save: &mut [u8], copy: usize, block: &[u8; BLOCK]) {
    for (i, byte) in block.iter().enumerate() {
        save[(BLOCKS[copy] + i) * 2 + 1] = *byte;
    }
}

fn sum(block: &[u8; BLOCK]) -> u16 {
    block[..BLOCK - 2].chunks_exact(2).fold(0u16, |sum, word| {
        let mixed = sum ^ u16be(word, 0);
        (mixed >> 1) ^ if mixed & 1 == 1 { 0x8810 } else { 0 }
    })
}

fn marked(block: &[u8; BLOCK]) -> bool {
    u16be(block, BLOCK - 4) == INTEGRITY
}

fn stored(block: &[u8; BLOCK]) -> u16 {
    u16be(block, BLOCK - 2)
}

fn used(block: &[u8; BLOCK], slot: usize) -> bool {
    block[slot * SLOT] & 0x80 == 0
}

impl SaveFormat for Sonic3K {
    fn releases(&self) -> &'static [Release] {
        &RELEASES
    }

    fn info(&self) -> FormatInfo {
        FormatInfo {
            id: "sonic-3-knuckles",
            game: "Sonic 3 & Knuckles",
            platform: "Mega Drive",
            notes: "Saves of the combined game from RetroArch (Genesis Plus GX). Sonic 3 on its \
                    own keeps no lives in its save and is not supported.",
        }
    }

    fn probe(&self, save: &[u8]) -> Probe {
        let end = (BLOCKS[1] + BLOCK) * 2;
        if save.len() < end
            || save.len() > 0x1_0000
            || save.iter().step_by(2).any(|even| *even != 0xFF)
        {
            return Probe::No;
        }
        let (first, second) = (block(save, 0), block(save, 1));
        if !marked(&first) || !marked(&second) {
            return Probe::No;
        }
        let good = |block: &[u8; BLOCK]| sum(block) == stored(block);
        match (good(&first), good(&second)) {
            (true, true) if first == second => Probe::Valid,
            (true, true) => Probe::Damaged {
                reason: "its two copies disagree".into(),
                repairable: false,
            },
            (false, false) if first == second => Probe::Damaged {
                reason: "both copies have a wrong checksum".into(),
                repairable: true,
            },
            _ => Probe::Damaged {
                reason: "one of its two copies is damaged; the game restores it from the other \
                         when it next starts"
                    .into(),
                repairable: false,
            },
        }
    }

    fn fields(&self, save: &[u8]) -> Vec<Field> {
        let block = block(save, 0);
        let mut out = Vec::new();
        for slot in (0..SLOTS).filter(|slot| used(&block, *slot)) {
            let data = &block[slot * SLOT..(slot + 1) * SLOT];
            let group = format!("Save slot {}", slot + 1);
            let mut add = |id: &str, label: &str, kind: FieldKind, value: u64| {
                out.push(Field::new(
                    format!("slot.{slot}.{id}"),
                    &group,
                    label,
                    kind,
                    Value::Number(value),
                ));
            };
            add(
                "character",
                "Character",
                FieldKind::Choice(CHARACTERS),
                u64::from(data[2] >> 4),
            );
            add(
                "lives",
                "Lives",
                FieldKind::Number { min: 1, max: 99 },
                data[8].into(),
            );
            add(
                "continues",
                "Continues",
                FieldKind::Number { min: 0, max: 99 },
                data[9].into(),
            );
            add("zone", "Zone number", FieldKind::ReadOnly, data[3].into());
        }
        out
    }

    fn write(&self, save: &mut [u8], id: &str, value: &Value) -> Result<(), EditError> {
        let unknown = || EditError::UnknownField(id.to_string());
        let mut parts = id.split('.');
        let (Some("slot"), Some(slot), Some(name)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(unknown());
        };
        let slot: usize = slot.parse().map_err(|_| unknown())?;
        let value = number(value)? as u8;
        let mut block = block(save, 0);
        let data = block
            .get_mut(slot * SLOT..(slot + 1) * SLOT)
            .ok_or_else(unknown)?;
        match name {
            "character" => data[2] = value << 4 | data[2] & 0x0F,
            "lives" => data[8] = value,
            "continues" => data[9] = value,
            _ => return Err(unknown()),
        }
        put_block(save, 0, &block);
        put_block(save, 1, &block);
        Ok(())
    }

    fn checksums(&self, save: &[u8]) -> Vec<Checksum> {
        ["Main copy", "Backup copy"]
            .iter()
            .enumerate()
            .map(|(copy, name)| {
                let block = block(save, copy);
                Checksum {
                    name: (*name).into(),
                    stored: stored(&block).into(),
                    expected: sum(&block).into(),
                }
            })
            .collect()
    }

    fn repair(&self, _original: &[u8], save: &mut [u8]) {
        for copy in 0..BLOCKS.len() {
            let mut block = block(save, copy);
            let sum = sum(&block);
            block[BLOCK - 2..].copy_from_slice(&sum.to_be_bytes());
            put_block(save, copy, &block);
        }
    }

    fn editable(&self, _save: &[u8]) -> Vec<Range<usize>> {
        BLOCKS
            .iter()
            .map(|start| start * 2..(start + BLOCK) * 2)
            .collect()
    }
}
