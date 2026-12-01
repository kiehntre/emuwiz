//! Final Fantasy VII (PlayStation) saves on a raw 128 KiB memory card.
//!
//! Layout: the PlayStation card directory as read by memory-card tools, and
//! the FF7 slot as documented by ff7tk and Apollo (facts only). The card is
//! shared with other games, so it is only ever exported as a new file, and no
//! byte outside FF7's own blocks may change.

use super::release::{Code, Release, same_layout, tested};
use super::{
    Checksum, EditError, Field, FieldKind, FormatInfo, Probe, SaveFormat, Value, number, put,
    u16le, u32le,
};
use std::ops::Range;

const SIZE: usize = 0x2_0000;
const BLOCK: usize = 0x2000;
const FRAME: usize = 0x80;
const CHECKSUM: usize = 0x200;
const SUMMED: Range<usize> = 0x204..0x12F4;
const PREVIEW_LEVEL: usize = 0x204;
const PREVIEW_GIL: usize = 0x220;
const CHARACTERS: usize = 0x254;
const CHARACTER: usize = 0x84;
const GIL: usize = 0xD7C;
const ITEMS: usize = 0x6FC;
const ITEM_SLOTS: usize = 320;
/// (id, label, offset in the character record)
const STATS: [(&str, &str, usize); 6] = [
    ("st", "Strength", 2),
    ("vi", "Vitality", 3),
    ("ma", "Magic", 4),
    ("sp", "Spirit", 5),
    ("de", "Dexterity", 6),
    ("lu", "Luck", 7),
];
/// Character records in a save; the seventh and eighth are shared by two
/// characters, so the name comes from the id stored in the record.
const RECORDS: usize = 9;
const NAMES: [&str; 11] = [
    "Cloud",
    "Barret",
    "Tifa",
    "Aerith",
    "Red XIII",
    "Yuffie",
    "Cait Sith",
    "Vincent",
    "Cid",
    "Young Cloud",
    "Sephiroth",
];
/// Western releases, named by the product code in the card's directory. The
/// Japanese ones differ, so their blocks are never taken for these.
static RELEASES: [Release; 5] = [
    tested(
        "usa",
        "USA",
        Code::Card("BASCUS-94163FF7-S"),
        "Final Fantasy VII (USA)",
    )
    .when(|card| holds(card, 0)),
    same_layout(
        "europe",
        "Europe",
        Code::Card("BESCES-00867FF7-S"),
        "Final Fantasy VII (Europe)",
    )
    .when(|card| holds(card, 1)),
    same_layout(
        "france",
        "France",
        Code::Card("BESCES-00868FF7-S"),
        "Final Fantasy VII (France)",
    )
    .when(|card| holds(card, 2)),
    same_layout(
        "germany",
        "Germany",
        Code::Card("BESCES-00869FF7-S"),
        "Final Fantasy VII (Germany)",
    )
    .when(|card| holds(card, 3)),
    same_layout(
        "spain",
        "Spain",
        Code::Card("BESCES-00900FF7-S"),
        "Final Fantasy VII (Spain)",
    )
    .when(|card| holds(card, 4)),
];

pub(super) struct Ff7Card;

fn crc(bytes: &[u8]) -> u16 {
    !bytes.iter().fold(0xFFFFu16, |crc, byte| {
        (0..8).fold(crc ^ u16::from(*byte) << 8, |crc, _| {
            crc << 1 ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 }
        })
    })
}

fn directory_ok(card: &[u8]) -> bool {
    card.starts_with(b"MC")
        && (0..16).all(|frame| {
            let frame = &card[frame * FRAME..(frame + 1) * FRAME];
            frame[..FRAME - 1].iter().fold(0, |x, b| x ^ b) == frame[FRAME - 1]
        })
}

/// Which release a directory frame's product code names.
fn release_in(frame: &[u8]) -> Option<usize> {
    RELEASES.iter().position(|release| match release.code {
        Code::Card(id) => frame[0x0A..].starts_with(id.as_bytes()),
        _ => false,
    })
}

fn release_of_block(card: &[u8], block: usize) -> Option<usize> {
    release_in(&card[block * FRAME..(block + 1) * FRAME])
}

fn holds(card: &[u8], release: usize) -> bool {
    saves(card)
        .into_iter()
        .any(|block| release_of_block(card, block) == Some(release))
}

/// Card blocks (1 to 15) that hold a live, single-block FF7 save.
fn saves(card: &[u8]) -> Vec<usize> {
    (1..16)
        .filter(|block| {
            let frame = &card[block * FRAME..(block + 1) * FRAME];
            frame[0] == 0x51
                && u32le(frame, 4) == BLOCK as u32
                && u16le(frame, 8) == 0xFFFF
                && release_in(frame).is_some()
        })
        .collect()
}

fn data(card: &[u8], block: usize) -> &[u8] {
    &card[block * BLOCK..(block + 1) * BLOCK]
}

/// The values the game keeps twice must agree before anything is trusted.
fn layout_ok(save: &[u8]) -> bool {
    save.starts_with(b"SC")
        && u32le(save, GIL) == u32le(save, PREVIEW_GIL)
        && (1..=99).contains(&save[PREVIEW_LEVEL])
}

impl SaveFormat for Ff7Card {
    fn unseen(&self) -> &'static [&'static str] {
        // Gil, the first stat and current HP were.
        &[
            "block.*.vi*",
            "block.*.ma*",
            "block.*.sp*",
            "block.*.de*",
            "block.*.lu*",
            "block.*.mp*",
            "block.*.it*",
        ]
    }

    fn releases(&self) -> &'static [Release] {
        &RELEASES
    }

    fn names(&self, card: &[u8]) -> Option<&'static Release> {
        let block = *saves(card).first()?;
        RELEASES.get(release_of_block(card, block)?)
    }

    fn info(&self) -> FormatInfo {
        FormatInfo {
            id: "ff7-ps1-card",
            game: "Final Fantasy VII (memory card)",
            platform: "PlayStation",
            notes: "US and European saves on a plain 128 KB card image. An edited copy of the \
                    card is exported; the card itself and the other games on it are not changed.",
        }
    }

    fn probe(&self, card: &[u8]) -> Probe {
        if card.len() != SIZE || !directory_ok(card) {
            return Probe::No;
        }
        let blocks = saves(card);
        if blocks.is_empty() {
            return Probe::No;
        }
        for block in blocks {
            let save = data(card, block);
            if !layout_ok(save) {
                return Probe::Damaged {
                    reason: format!(
                        "the Final Fantasy VII save in block {block} is not laid out as expected"
                    ),
                    repairable: false,
                };
            }
            if crc(&save[SUMMED]) != u16le(save, CHECKSUM) {
                return Probe::Damaged {
                    reason: format!(
                        "the Final Fantasy VII save in block {block} has a wrong checksum"
                    ),
                    repairable: true,
                };
            }
        }
        Probe::Valid
    }

    fn fields(&self, card: &[u8]) -> Vec<Field> {
        let mut out = Vec::new();
        for block in saves(card) {
            let save = data(card, block);
            let group = format!("Block {block}");
            out.push(Field::new(
                format!("block.{block}.gil"),
                &group,
                "Gil",
                FieldKind::Number {
                    min: 0,
                    max: 99_999_999,
                },
                Value::Number(u32le(save, GIL).into()),
            ));
            for index in 0..RECORDS {
                let at = CHARACTERS + index * CHARACTER;
                let Some(name) = NAMES.get(usize::from(save[at])) else {
                    continue;
                };
                let max_hp = u16le(save, at + 0x38);
                let hp = u16le(save, at + 0x2C);
                let max_mp = u16le(save, at + 0x3A);
                let mp = u16le(save, at + 0x30);
                if max_hp == 0 || hp > max_hp || mp > max_mp {
                    continue;
                }
                let group = format!("Block {block}: {name}");
                // Not recruited yet: the game fills the record in later.
                if !(1..=99).contains(&save[at + 1])
                    || STATS.iter().any(|(.., offset)| save[at + offset] == 0)
                {
                    continue;
                }
                for (id, label, offset) in STATS {
                    out.push(Field::new(
                        format!("block.{block}.{id}{index}"),
                        &group,
                        label,
                        FieldKind::Number { min: 1, max: 255 },
                        Value::Number(save[at + offset].into()),
                    ));
                }
                for (id, label, value, max) in [
                    ("hp", "Current HP", hp, max_hp),
                    ("mp", "Current MP", mp, max_mp),
                ] {
                    out.push(Field::new(
                        format!("block.{block}.{id}{index}"),
                        &group,
                        label,
                        FieldKind::Number {
                            min: 0,
                            max: max.into(),
                        },
                        Value::Number(value.into()),
                    ));
                }
            }
            let group = format!("Block {block}: Items");
            for slot in 0..ITEM_SLOTS {
                let raw = u16le(save, ITEMS + slot * 2);
                if raw == 0xFFFF || raw >> 9 == 0 {
                    continue;
                }
                out.push(Field::new(
                    format!("block.{block}.it{slot}"),
                    &group,
                    format!("Slot {} (item {}) quantity", slot + 1, raw & 0x1FF),
                    FieldKind::Number { min: 1, max: 99 },
                    Value::Number((raw >> 9).into()),
                ));
            }
        }
        out
    }

    fn write(&self, card: &mut [u8], id: &str, value: &Value) -> Result<(), EditError> {
        let unknown = || EditError::UnknownField(id.to_string());
        let mut parts = id.split('.');
        let (Some("block"), Some(block), Some(name)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(unknown());
        };
        let block: usize = block.parse().map_err(|_| unknown())?;
        if !saves(card).contains(&block) {
            return Err(unknown());
        }
        let value = number(value)?;
        let save = &mut card[block * BLOCK..(block + 1) * BLOCK];
        if name == "gil" {
            put(save, GIL, &(value as u32).to_le_bytes());
            put(save, PREVIEW_GIL, &(value as u32).to_le_bytes());
            return Ok(());
        }
        let (field, index) = name.split_at_checked(2).ok_or_else(unknown)?;
        let index: usize = index.parse().map_err(|_| unknown())?;
        if field == "it" && index < ITEM_SLOTS {
            let at = ITEMS + index * 2;
            let raw = u16le(save, at) & 0x1FF | (value as u16) << 9;
            put(save, at, &raw.to_le_bytes());
            return Ok(());
        }
        if let Some((.., offset)) = STATS.iter().find(|(id, ..)| *id == field)
            && index < RECORDS
        {
            save[CHARACTERS + index * CHARACTER + offset] = value as u8;
            return Ok(());
        }
        let offset = match field {
            "hp" => 0x2C,
            "mp" => 0x30,
            _ => return Err(unknown()),
        };
        if index >= RECORDS {
            return Err(unknown());
        }
        put(
            save,
            CHARACTERS + index * CHARACTER + offset,
            &(value as u16).to_le_bytes(),
        );
        Ok(())
    }

    fn checksums(&self, card: &[u8]) -> Vec<Checksum> {
        saves(card)
            .into_iter()
            .map(|block| {
                let save = data(card, block);
                Checksum {
                    name: format!("Block {block}"),
                    stored: u16le(save, CHECKSUM).into(),
                    expected: crc(&save[SUMMED]).into(),
                }
            })
            .collect()
    }

    fn repair(&self, original: &[u8], card: &mut [u8]) {
        for block in saves(original) {
            let sum = crc(&data(card, block)[SUMMED]);
            put(card, block * BLOCK + CHECKSUM, &sum.to_le_bytes());
        }
    }

    fn editable(&self, card: &[u8]) -> Vec<Range<usize>> {
        saves(card)
            .into_iter()
            .map(|block| block * BLOCK..(block + 1) * BLOCK)
            .collect()
    }

    fn shared_container(&self) -> bool {
        true
    }
}
