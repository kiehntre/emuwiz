//! Pokémon Red and Blue (Game Boy, international releases).
//!
//! Layout: pret/pokered symbols and PKHeX's documented offsets (facts only).
//! One 8-bit checksum covers the main block, which is too weak alone, so the
//! party lists, the current box and the money must also be well formed.
//! Yellow and Japanese saves are refused.

use super::release::{Code, Release, loaded, same_layout, tested, unsupported};
use super::{
    Checksum, EditError, Field, FieldKind, FormatInfo, Probe, SaveFormat, Value, bcd, number, put,
    put_bcd, set_bit, u16be,
};

const SIZE: usize = 0x8000;
const DATA: std::ops::Range<usize> = 0x2598..0x3523;
const CHECKSUM: usize = 0x3523;
const NAME: usize = 0x2598;
const BAG: usize = 0x25C9;
const MONEY: usize = 0x25F3;
const RIVAL: usize = 0x25F6;
const BADGES: usize = 0x2602;
const PIKACHU_FRIENDSHIP: usize = 0x271C;
const COINS: usize = 0x2850;
const HOURS: usize = 0x2CED;
const PARTY: usize = 0x2F2C;
const MONS: usize = 0x2F34;
const MON: usize = 44;
const NICKNAMES: usize = 0x307E;
const BOX: usize = 0x30C0;
const NAME_BYTES: usize = 11;

const BADGE_NAMES: [&str; 8] = [
    "Boulder", "Cascade", "Thunder", "Rainbow", "Soul", "Marsh", "Volcano", "Earth",
];

static RELEASES: [Release; 7] = [
    tested(
        "usa",
        "Red, USA, Europe",
        Code::GameBoy(0x91E6),
        "Pokemon - Red Version (USA, Europe) (SGB Enhanced)",
    ),
    tested(
        "germany",
        "Red, Germany",
        Code::GameBoy(0x5CDC),
        "Pokemon - Rote Edition (Germany) (SGB Enhanced)",
    ),
    tested(
        "france",
        "Red, France",
        Code::GameBoy(0x7AFC),
        "Pokemon - Version Rouge (France) (SGB Enhanced)",
    ),
    loaded(
        "loaded",
        "Red, Italy, Spain; Blue, USA, Europe",
        Code::GameBoy(0x89D2),
        "Pokemon - Versione Rossa (Italy) (SGB Enhanced)",
    )
    .also(&[
        (
            Code::GameBoy(0x384A),
            "Pokemon - Edicion Roja (Spain) (SGB Enhanced)",
        ),
        (
            Code::GameBoy(0x9D0A),
            "Pokemon - Blue Version (USA, Europe) (SGB Enhanced)",
        ),
    ]),
    same_layout(
        "other",
        "Blue in other languages",
        Code::GameBoy(0x2EBC),
        "Pokemon - Blaue Edition (Germany) (SGB Enhanced)",
    )
    .also(&[
        (
            Code::GameBoy(0x56A4),
            "Pokemon - Version Bleue (France) (SGB Enhanced)",
        ),
        (
            Code::GameBoy(0x5E9C),
            "Pokemon - Versione Blu (Italy) (SGB Enhanced)",
        ),
        (
            Code::GameBoy(0x14D7),
            "Pokemon - Edicion Azul (Spain) (SGB Enhanced)",
        ),
    ]),
    // The Japanese game calls the western save broken.
    unsupported(
        "japan",
        "Japan",
        Code::GameBoy(0xA2C1),
        "Pocket Monsters - Aka (Japan) (SGB Enhanced)",
    )
    .also(&[
        (
            Code::GameBoy(0xB866),
            "Pocket Monsters - Aka (Japan) (Rev 1) (SGB Enhanced)",
        ),
        (
            Code::GameBoy(0xDDD5),
            "Pocket Monsters - Midori (Japan) (SGB Enhanced)",
        ),
        (
            Code::GameBoy(0xF547),
            "Pocket Monsters - Midori (Japan) (Rev 1) (SGB Enhanced)",
        ),
        (
            Code::GameBoy(0xDC36),
            "Pocket Monsters - Ao (Japan) (SGB Enhanced)",
        ),
    ])
    .when(|_| false),
    // A Yellow save is told apart by the bytes it keeps; see `probe`.
    unsupported(
        "yellow",
        "Yellow",
        Code::GameBoy(0x047C),
        "Pokemon - Yellow Version - Special Pikachu Edition (USA, Europe) (CGB+SGB Enhanced)",
    )
    .also(&[
        (
            Code::GameBoy(0x66FB),
            "Pokemon - Gelbe Edition - Special Pikachu Edition (Germany) (CGB+SGB Enhanced)",
        ),
        (
            Code::GameBoy(0xB7C1),
            "Pokemon - Version Jaune - Edition Speciale Pikachu (France) (CGB+SGB Enhanced)",
        ),
        (
            Code::GameBoy(0x4E8F),
            "Pokemon - Versione Gialla - Speciale Edizione Pikachu (Italy) (CGB+SGB Enhanced)",
        ),
        (
            Code::GameBoy(0x5637),
            "Pokemon - Edicion Amarilla - Edicion Especial Pikachu (Spain) (CGB+SGB Enhanced)",
        ),
    ])
    .when(|_| false),
];

pub(super) struct Gen1;

/// Signs and letters besides A to Z, by byte. 0xC0 to 0xC5 are the German
/// letters, read but not typed: other games may not have them.
const LETTERS: [(u8, char); 26] = [
    (0x7F, ' '),
    (0x9A, '('),
    (0x9B, ')'),
    (0x9C, ':'),
    (0x9D, ';'),
    (0x9E, '['),
    (0x9F, ']'),
    (0xC0, 'Ä'),
    (0xC1, 'Ö'),
    (0xC2, 'Ü'),
    (0xC3, 'ä'),
    (0xC4, 'ö'),
    (0xC5, 'ü'),
    (0xE0, '’'),
    (0xE1, 'ᴾ'),
    (0xE2, 'ᴹ'),
    (0xE3, '-'),
    (0xE6, '?'),
    (0xE7, '!'),
    (0xE8, '.'),
    (0xEF, '♂'),
    (0xF1, '×'),
    (0xF3, '/'),
    (0xF4, ','),
    (0xF5, '♀'),
    // The naming screen's full stop, beside the text's.
    (0xF2, '․'),
];
/// Letters that differ between the languages.
const FOREIGN: char = '\u{FFFD}';

fn letter(byte: u8) -> Option<char> {
    Some(match byte {
        0x80..=0x99 => char::from(b'A' + (byte - 0x80)),
        0xA0..=0xB9 => char::from(b'a' + (byte - 0xA0)),
        0xF6..=0xFF => char::from(b'0' + (byte - 0xF6)),
        0xBA..=0xBF | 0xC6..=0xD7 => FOREIGN,
        _ => LETTERS.iter().find(|(code, _)| *code == byte)?.1,
    })
}

fn text(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|byte| *byte == 0x50)?;
    bytes[..end].iter().map(|byte| letter(*byte)).collect()
}

fn encode(text: &str) -> Result<Vec<u8>, EditError> {
    let mut out = Vec::new();
    for c in text.chars() {
        let byte = (0..=0xFF)
            .filter(|byte| !(0xBA..=0xD7).contains(byte))
            .find(|byte| letter(*byte) == Some(c));
        out.push(byte.ok_or_else(|| {
            EditError::BadText("use only letters, digits and signs these games have".into())
        })?);
    }
    out.push(0x50);
    Ok(out)
}

fn sum(save: &[u8]) -> u8 {
    !save[DATA].iter().fold(0u8, |sum, b| sum.wrapping_add(*b))
}

/// A count, that many ids, then an 0xFF end mark.
fn list_ok(save: &[u8], at: usize, max: usize, stride: usize) -> bool {
    let count = usize::from(save[at]);
    count <= max && save[at + 1 + count * stride] == 0xFF
}

fn structure(save: &[u8]) -> bool {
    list_ok(save, PARTY, 6, 1)
        && list_ok(save, BOX, 20, 1)
        && list_ok(save, BAG, 20, 2)
        && bcd(&save[MONEY..MONEY + 3]).is_some()
        && bcd(&save[COINS..COINS + 2]).is_some()
        && text(&save[NAME..NAME + NAME_BYTES]).is_some_and(|name| !name.is_empty())
        && save[HOURS + 2] < 60
        && save[HOURS + 3] < 60
        && (0..usize::from(save[PARTY])).all(|i| {
            let mon = MONS + i * MON;
            (1..=100).contains(&save[mon + 0x21])
                && u16be(save, mon + 1) <= u16be(save, mon + 0x22)
                && save[mon] == save[PARTY + 1 + i]
        })
}

impl SaveFormat for Gen1 {
    fn unseen(&self) -> &'static [&'static str] {
        &["coins"]
    }

    fn releases(&self) -> &'static [Release] {
        &RELEASES
    }

    fn info(&self) -> FormatInfo {
        FormatInfo {
            id: "pokemon-red-blue",
            game: "Pokémon Red / Blue",
            platform: "Game Boy",
            notes: "International versions. Yellow and Japanese saves are refused. Boxed \
                    Pokémon are not edited.",
        }
    }

    fn probe(&self, save: &[u8]) -> Probe {
        if save.len() != SIZE || !structure(save) || sum(save) != save[CHECKSUM] {
            return Probe::No;
        }
        if save[PIKACHU_FRIENDSHIP] != 0 {
            return Probe::Damaged {
                reason: "it appears to be Pokémon Yellow, which is not supported yet".into(),
                repairable: false,
            };
        }
        Probe::Valid
    }

    fn fields(&self, save: &[u8]) -> Vec<Field> {
        let trainer = "Trainer";
        let number = |id: &str, group: &str, label: &str, max: u64, value: u64| {
            Field::new(
                id,
                group,
                label,
                FieldKind::Number { min: 0, max },
                Value::Number(value),
            )
        };
        let name = |at: usize| text(&save[at..at + NAME_BYTES]).unwrap_or_default();
        let mut out = vec![
            Field::new(
                "name",
                trainer,
                "Player name",
                if save[NAME..NAME + 8]
                    .iter()
                    .take_while(|byte| **byte != 0x50)
                    .any(|byte| (0xBA..=0xD7).contains(byte))
                {
                    FieldKind::ReadOnly
                } else {
                    FieldKind::Text { max_chars: 7 }
                },
                Value::Text(name(NAME)),
            ),
            Field::new(
                "rival",
                trainer,
                "Rival name",
                FieldKind::ReadOnly,
                Value::Text(name(RIVAL)),
            ),
            number(
                "money",
                trainer,
                "Money",
                999_999,
                bcd(&save[MONEY..MONEY + 3]).unwrap_or(0),
            ),
            number(
                "coins",
                trainer,
                "Game Corner coins",
                9_999,
                bcd(&save[COINS..COINS + 2]).unwrap_or(0),
            ),
            number(
                "hours",
                trainer,
                "Play time: hours",
                255,
                save[HOURS].into(),
            ),
            number(
                "minutes",
                trainer,
                "Play time: minutes",
                59,
                save[HOURS + 2].into(),
            ),
        ];
        for (bit, badge) in BADGE_NAMES.iter().enumerate() {
            out.push(Field::new(
                format!("badge.{bit}"),
                "Badges",
                format!("{badge} Badge"),
                FieldKind::Toggle,
                Value::Toggle(save[BADGES] >> bit & 1 == 1),
            ));
        }
        for i in 0..usize::from(save[BAG]) {
            out.push(Field::new(
                format!("bag.{i}"),
                "Bag",
                format!(
                    "Slot {} (item {:02X}) quantity",
                    i + 1,
                    save[BAG + 1 + i * 2]
                ),
                FieldKind::Number { min: 1, max: 99 },
                Value::Number(save[BAG + 2 + i * 2].into()),
            ));
        }
        for i in 0..usize::from(save[PARTY]) {
            let at = MONS + i * MON;
            let group = format!("Party {}: {}", i + 1, name(NICKNAMES + i * NAME_BYTES));
            out.push(Field::new(
                format!("party.{i}.level"),
                &group,
                "Level",
                FieldKind::ReadOnly,
                Value::Number(save[at + 0x21].into()),
            ));
            out.push(number(
                &format!("party.{i}.hp"),
                &group,
                "Current HP",
                u16be(save, at + 0x22).into(),
                u16be(save, at + 1).into(),
            ));
            for slot in (0..4).filter(|slot| save[at + 8 + slot] != 0) {
                // The top two bits count PP Ups and are kept.
                out.push(number(
                    &format!("party.{i}.pp{slot}"),
                    &group,
                    &format!("Move {} PP", slot + 1),
                    63,
                    u64::from(save[at + 0x1D + slot] & 0x3F),
                ));
            }
        }
        out
    }

    fn write(&self, save: &mut [u8], id: &str, value: &Value) -> Result<(), EditError> {
        let parts: Vec<&str> = id.split('.').collect();
        let index = |text: &str| {
            text.parse::<usize>()
                .map_err(|_| EditError::UnknownField(id.to_string()))
        };
        match parts.as_slice() {
            ["name"] => {
                let Value::Text(name) = value else {
                    return Err(EditError::WrongType("Player name".into()));
                };
                put(save, NAME, &encode(name)?);
            }
            ["money"] => put_bcd(&mut save[MONEY..MONEY + 3], number(value)?),
            ["coins"] => put_bcd(&mut save[COINS..COINS + 2], number(value)?),
            ["hours"] => save[HOURS] = number(value)? as u8,
            ["minutes"] => save[HOURS + 2] = number(value)? as u8,
            ["badge", bit] => {
                let bit = index(bit)? as u32;
                set_bit(&mut save[BADGES], bit, number(value)? != 0);
            }
            ["bag", slot] => save[BAG + 2 + index(slot)? * 2] = number(value)? as u8,
            ["party", mon, "hp"] => {
                let at = MONS + index(mon)? * MON + 1;
                put(save, at, &(number(value)? as u16).to_be_bytes());
            }
            ["party", mon, pp] if pp.starts_with("pp") => {
                let at = MONS + index(mon)? * MON + 0x1D + index(&pp[2..])?;
                save[at] = save[at] & 0xC0 | number(value)? as u8;
            }
            _ => return Err(EditError::UnknownField(id.to_string())),
        }
        Ok(())
    }

    fn checksums(&self, save: &[u8]) -> Vec<Checksum> {
        vec![Checksum {
            name: "Main data".into(),
            stored: save[CHECKSUM].into(),
            expected: sum(save).into(),
        }]
    }

    fn repair(&self, _original: &[u8], save: &mut [u8]) {
        save[CHECKSUM] = sum(save);
    }
}
