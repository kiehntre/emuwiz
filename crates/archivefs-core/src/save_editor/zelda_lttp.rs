//! The Legend of Zelda: A Link to the Past (SNES, 8 KiB, US and European
//! releases).
//!
//! Layout: snesrev/zelda3 (MIT) and the jpdasm disassembly (facts only).
//! Three files of 0x500 bytes with a marker and a checksum, and a mirror of
//! each 0xF00 later. A file is only edited when its marker and checksum are
//! right; its mirror is updated only if it matched before, so a mirror the
//! game has not written yet stays as it is.

use super::release::{Code, Release, loaded, tested, unsupported};
use super::{
    Checksum, EditError, Field, FieldKind, FormatInfo, Probe, SaveFormat, Value, number, put,
    set_bit, u16le,
};
use std::ops::Range;

const SIZE: usize = 0x2000;
const FILE: usize = 0x500;
const FILES: usize = 3;
const MIRROR: usize = 0xF00;
const MARKER: usize = 0x3E5;
const CHECKSUM: usize = 0x4FE;
const RUPEES: usize = 0x360;
const RUPEES_SHOWN: usize = 0x362;
const MAX_HEALTH: usize = 0x36C;
const HEALTH: usize = 0x36D;

static RELEASES: [Release; 6] = [
    tested(
        "usa",
        "USA",
        Code::Snes(0xAF0D),
        "Legend of Zelda, The - A Link to the Past (USA)",
    ),
    loaded(
        "europe",
        "Europe",
        Code::Snes(0x75B9),
        "Legend of Zelda, The - A Link to the Past (Europe)",
    ),
    loaded(
        "germany",
        "Germany",
        Code::Snes(0x50B6),
        "Legend of Zelda, The - A Link to the Past (Germany)",
    ),
    loaded(
        "france",
        "France",
        Code::Snes(0x65AE),
        "Legend of Zelda, The - A Link to the Past (France)",
    ),
    loaded(
        "canada",
        "Canada (French)",
        Code::Snes(0xB8BC),
        "Legend of Zelda, The - A Link to the Past (Canada) (Fr)",
    ),
    // The Japanese game treats the western save as none and starts a new one.
    unsupported(
        "japan",
        "Japan",
        Code::Snes(0xCDC8),
        "Zelda no Densetsu - Kamigami no Triforce (Japan)",
    )
    .also(&[
        (
            Code::Snes(0x0D90),
            "Zelda no Densetsu - Kamigami no Triforce (Japan) (Rev 1)",
        ),
        (
            Code::Snes(0x0BE3),
            "Zelda no Densetsu - Kamigami no Triforce (Japan) (Rev 2)",
        ),
    ])
    .when(|_| false),
];

pub(super) struct Lttp;

type Options = &'static [(u64, &'static str)];

const HAVE: Options = &[(0, "None"), (1, "Have it")];
const BOTTLE: Options = &[
    (0, "None"),
    (2, "Empty bottle"),
    (3, "Red potion"),
    (4, "Green potion"),
    (5, "Blue potion"),
    (6, "Fairy"),
    (7, "Bee"),
    (8, "Good bee"),
];
/// (id, label, offset, choices)
const ITEMS: [(&str, &str, usize, Options); 26] = [
    (
        "bow",
        "Bow",
        0x340,
        &[
            (0, "None"),
            (1, "Bow"),
            (2, "Bow and arrows"),
            (3, "Silver bow"),
            (4, "Silver bow and arrows"),
        ],
    ),
    (
        "boomerang",
        "Boomerang",
        0x341,
        &[(0, "None"), (1, "Blue"), (2, "Red")],
    ),
    ("hookshot", "Hookshot", 0x342, HAVE),
    ("firerod", "Fire Rod", 0x345, HAVE),
    ("icerod", "Ice Rod", 0x346, HAVE),
    ("bombos", "Bombos", 0x347, HAVE),
    ("ether", "Ether", 0x348, HAVE),
    ("quake", "Quake", 0x349, HAVE),
    ("lamp", "Lamp", 0x34A, HAVE),
    ("hammer", "Magic Hammer", 0x34B, HAVE),
    (
        "flute",
        "Shovel / Flute",
        0x34C,
        &[
            (0, "None"),
            (1, "Shovel"),
            (2, "Flute"),
            (3, "Flute (bird freed)"),
        ],
    ),
    ("net", "Bug Net", 0x34D, HAVE),
    ("book", "Book of Mudora", 0x34E, HAVE),
    ("somaria", "Cane of Somaria", 0x350, HAVE),
    ("byrna", "Cane of Byrna", 0x351, HAVE),
    ("cape", "Magic Cape", 0x352, HAVE),
    (
        "mirror",
        "Magic Mirror",
        0x353,
        &[(0, "None"), (1, "Letter"), (2, "Magic Mirror")],
    ),
    (
        "gloves",
        "Gloves",
        0x354,
        &[(0, "None"), (1, "Power Glove"), (2, "Titan's Mitt")],
    ),
    ("flippers", "Zora's Flippers", 0x356, HAVE),
    ("pearl", "Moon Pearl", 0x357, HAVE),
    (
        "sword",
        "Sword",
        0x359,
        &[
            (0, "None"),
            (1, "Fighter's Sword"),
            (2, "Master Sword"),
            (3, "Tempered Sword"),
            (4, "Golden Sword"),
        ],
    ),
    (
        "shield",
        "Shield",
        0x35A,
        &[
            (0, "None"),
            (1, "Fighter's Shield"),
            (2, "Fire Shield"),
            (3, "Mirror Shield"),
        ],
    ),
    (
        "armour",
        "Tunic",
        0x35B,
        &[(0, "Green"), (1, "Blue"), (2, "Red")],
    ),
    ("bottle1", "Bottle 1", 0x35C, BOTTLE),
    ("bottle2", "Bottle 2", 0x35D, BOTTLE),
    ("bottle3", "Bottle 3", 0x35E, BOTTLE),
];
const BOTTLE4: (&str, &str, usize, Options) = ("bottle4", "Bottle 4", 0x35F, BOTTLE);
/// (id, label, offset, most)
const COUNTS: [(&str, &str, usize, u64); 4] = [
    ("bombs", "Bombs", 0x343, 50),
    ("arrows", "Arrows", 0x377, 70),
    ("magic", "Magic", 0x36E, 0x80),
    ("pieces", "Pieces of Heart", 0x36B, 3),
];

fn sum(file: &[u8]) -> u16 {
    file[..CHECKSUM]
        .chunks_exact(2)
        .fold(0x5A5Au16, |sum, word| sum.wrapping_sub(u16le(word, 0)))
}

fn marked(file: &[u8]) -> bool {
    u16le(file, MARKER) == 0x55AA
}

fn good(file: &[u8]) -> bool {
    marked(file) && sum(file) == u16le(file, CHECKSUM)
}

fn slot(index: usize) -> Range<usize> {
    index * FILE..(index + 1) * FILE
}

fn mirror(index: usize) -> Range<usize> {
    index * FILE + MIRROR..(index + 1) * FILE + MIRROR
}

fn items() -> impl Iterator<Item = (&'static str, &'static str, usize, Options)> {
    ITEMS.into_iter().chain(std::iter::once(BOTTLE4))
}

/// Health is stored in eighths of a heart.
fn health_ok(file: &[u8]) -> bool {
    let (max, now) = (file[MAX_HEALTH], file[HEALTH]);
    max.is_multiple_of(8) && (0x18..=0xA0).contains(&max) && now <= max
}

impl SaveFormat for Lttp {
    fn releases(&self) -> &'static [Release] {
        &RELEASES
    }

    fn info(&self) -> FormatInfo {
        FormatInfo {
            id: "zelda-lttp",
            game: "The Legend of Zelda: A Link to the Past",
            platform: "SNES",
            notes: "US and European releases. Japanese saves use another layout and are refused.",
        }
    }

    fn probe(&self, save: &[u8]) -> Probe {
        if save.len() != SIZE {
            return Probe::No;
        }
        let mut any = false;
        let mut damaged: Option<(String, bool)> = None;
        for index in 0..FILES {
            let file = &save[slot(index)];
            if !marked(file) {
                continue;
            }
            any = true;
            let (reason, repairable) = if !good(file) {
                if good(&save[mirror(index)]) {
                    let reason = format!(
                        "file {} has a wrong checksum, but its mirror is intact and the game \
                         restores it when the save is loaded",
                        index + 1
                    );
                    (reason, false)
                } else {
                    let reason = format!("file {} has a wrong checksum", index + 1);
                    (reason, health_ok(file))
                }
            } else if !health_ok(file) {
                let reason = format!("file {} has impossible health values", index + 1);
                (reason, false)
            } else {
                continue;
            };
            // A repair covers the whole save, so one file that must not be
            // repaired rules it out.
            match &damaged {
                Some((_, true)) if !repairable => damaged = Some((reason, false)),
                Some(_) => {}
                None => damaged = Some((reason, repairable)),
            }
        }
        if let Some((reason, repairable)) = damaged {
            return Probe::Damaged { reason, repairable };
        }
        if any { Probe::Valid } else { Probe::No }
    }

    fn fields(&self, save: &[u8]) -> Vec<Field> {
        let mut out = Vec::new();
        for index in (0..FILES).filter(|index| marked(&save[slot(*index)])) {
            let file = &save[slot(index)];
            let group = |name: &str| format!("File {}: {name}", index + 1);
            let key = |id: &str| format!("file.{index}.{id}");
            let mut count = |id: &str, name: &str, label: &str, min: u64, max: u64, value: u64| {
                out.push(Field::new(
                    key(id),
                    &group(name),
                    label,
                    FieldKind::Number { min, max },
                    Value::Number(value),
                ));
            };
            count(
                "rupees",
                "Link",
                "Rupees",
                0,
                999,
                u16le(file, RUPEES).into(),
            );
            count(
                "hearts",
                "Link",
                "Heart containers",
                3,
                20,
                u64::from(file[MAX_HEALTH] / 8),
            );
            count(
                "health",
                "Link",
                "Health now (8 per heart)",
                8,
                file[MAX_HEALTH].into(),
                file[HEALTH].into(),
            );
            for (id, label, at, max) in COUNTS {
                count(id, "Link", label, 0, max, file[at].into());
            }
            out.push(Field::new(
                key("boots"),
                &group("Items"),
                "Pegasus Boots",
                FieldKind::Toggle,
                Value::Toggle(file[0x355] != 0),
            ));
            for (id, label, at, options) in items() {
                out.push(Field::new(
                    key(id),
                    &group("Items"),
                    label,
                    FieldKind::Choice(options),
                    Value::Number(file[at].into()),
                ));
            }
        }
        out
    }

    fn write(&self, save: &mut [u8], id: &str, value: &Value) -> Result<(), EditError> {
        let unknown = || EditError::UnknownField(id.to_string());
        let mut parts = id.split('.');
        let (Some("file"), Some(index), Some(name)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(unknown());
        };
        let index: usize = index.parse().map_err(|_| unknown())?;
        let value = number(value)?;
        let file = &mut save[slot(index)];
        match name {
            "rupees" => {
                put(file, RUPEES, &(value as u16).to_le_bytes());
                put(file, RUPEES_SHOWN, &(value as u16).to_le_bytes());
            }
            "hearts" => {
                file[MAX_HEALTH] = value as u8 * 8;
                file[HEALTH] = file[HEALTH].min(file[MAX_HEALTH]);
            }
            "health" => file[HEALTH] = value as u8,
            "boots" => {
                file[0x355] = value as u8;
                set_bit(&mut file[0x379], 2, value != 0);
            }
            name => {
                if let Some((.., at, _)) = COUNTS.iter().find(|(id, ..)| *id == name) {
                    file[*at] = value as u8;
                } else if let Some((.., at, _)) = items().find(|(id, ..)| *id == name) {
                    file[at] = value as u8;
                } else {
                    return Err(unknown());
                }
            }
        }
        Ok(())
    }

    fn checksums(&self, save: &[u8]) -> Vec<Checksum> {
        (0..FILES)
            .filter(|index| marked(&save[slot(*index)]))
            .map(|index| {
                let file = &save[slot(index)];
                Checksum {
                    name: format!("File {}", index + 1),
                    stored: u16le(file, CHECKSUM).into(),
                    expected: sum(file).into(),
                }
            })
            .collect()
    }

    fn repair(&self, original: &[u8], save: &mut [u8]) {
        for index in (0..FILES).filter(|index| marked(&original[slot(*index)])) {
            let sum = sum(&save[slot(index)]);
            put(&mut save[slot(index)], CHECKSUM, &sum.to_le_bytes());
            if original[slot(index)] == original[mirror(index)] {
                save.copy_within(slot(index), mirror(index).start);
            }
        }
    }

    fn editable(&self, save: &[u8]) -> Vec<Range<usize>> {
        (0..FILES)
            .filter(|index| marked(&save[slot(*index)]))
            .flat_map(|index| [slot(index), mirror(index)])
            .collect()
    }
}
