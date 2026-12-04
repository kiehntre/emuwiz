//! Pokémon Ruby/Sapphire, Emerald and FireRed/LeafGreen (Game Boy Advance,
//! 128 KiB flash).
//!
//! Layout: the pret decompilations and PKHeX's documented offsets (facts
//! only). Two save slots of 14 rotating sections; the newer valid slot is the
//! one the game loads and the only one edited. The other slot (the previous
//! save) is left as it is. All 14 section checksums must match with the
//! section sizes of exactly one game.

use super::release::{Code as Rom, Release, loaded, same_layout, tested, unsupported, untested};
use super::{
    Checksum, EditError, Field, FieldKind, FormatInfo, Probe, SaveFormat, Value, number, put,
    set_bit, u16le, u32le,
};
use std::ops::Range;

const SIZE: usize = 0x2_0000;
const SECTOR: usize = 0x1000;
const SECTIONS: usize = 14;
const PAYLOAD: usize = 0xF80;
const FOOTER: usize = 0xFF4;
const SIGNATURE: u32 = 0x0801_2025;
const NAME_BYTES: usize = 8;
const MONEY_MAX: u32 = 999_999;
const COINS_MAX: u16 = 9_999;

static RUBY_SAPPHIRE_RELEASES: [Release; 6] = [
    tested(
        "usa",
        "Ruby, USA, Europe (Rev 0)",
        Rom::Cart("AXVE", 0),
        "Pokemon - Ruby Version (USA, Europe)",
    ),
    tested(
        "germany",
        "Ruby, Germany (Rev 0)",
        Rom::Cart("AXVD", 0),
        "Pokemon - Rubin-Edition (Germany)",
    ),
    loaded(
        "loaded",
        "Ruby, France, Italy, Spain; Sapphire, USA, Europe (Rev 0)",
        Rom::Cart("AXPE", 0),
        "Pokemon - Sapphire Version (USA, Europe)",
    )
    .also(&[
        (Rom::Cart("AXVF", 0), "Pokemon - Version Rubis (France)"),
        (Rom::Cart("AXVI", 0), "Pokemon - Versione Rubino (Italy)"),
        (Rom::Cart("AXVS", 0), "Pokemon - Edicion Rubi (Spain)"),
    ]),
    tested(
        "usa-rev2",
        "Ruby, USA, Europe (Rev 2)",
        Rom::Cart("AXVE", 2),
        "Pokemon - Ruby Version (USA, Europe) (Rev 2)",
    ),
    // Each release's own in-game save, edited like the tested releases':
    // the same bytes changed, checksums repaired, Undo exact.
    same_layout(
        "other",
        "Other US and European revisions, and Sapphire in other languages",
        Rom::Cart("AXVE", 1),
        "Pokemon - Ruby Version (USA, Europe) (Rev 1)",
    )
    .also(&[
        (
            Rom::Cart("AXPE", 1),
            "Pokemon - Sapphire Version (USA, Europe) (Rev 1)",
        ),
        (
            Rom::Cart("AXPE", 2),
            "Pokemon - Sapphire Version (USA, Europe) (Rev 2)",
        ),
        (
            Rom::Cart("AXVD", 1),
            "Pokemon - Rubin-Edition (Germany) (Rev 1)",
        ),
        (Rom::Cart("AXPD", 0), "Pokemon - Saphir-Edition (Germany)"),
        (
            Rom::Cart("AXPD", 1),
            "Pokemon - Saphir-Edition (Germany) (Rev 1)",
        ),
        (
            Rom::Cart("AXVF", 1),
            "Pokemon - Version Rubis (France) (Rev 1)",
        ),
        (Rom::Cart("AXPF", 0), "Pokemon - Version Saphir (France)"),
        (
            Rom::Cart("AXPF", 1),
            "Pokemon - Version Saphir (France) (Rev 1)",
        ),
        (
            Rom::Cart("AXVI", 1),
            "Pokemon - Versione Rubino (Italy) (Rev 1)",
        ),
        (Rom::Cart("AXPI", 0), "Pokemon - Versione Zaffiro (Italy)"),
        (
            Rom::Cart("AXPI", 1),
            "Pokemon - Versione Zaffiro (Italy) (Rev 1)",
        ),
        (
            Rom::Cart("AXVS", 1),
            "Pokemon - Edicion Rubi (Spain) (Rev 1)",
        ),
        (Rom::Cart("AXPS", 0), "Pokemon - Edicion Zafiro (Spain)"),
        (
            Rom::Cart("AXPS", 1),
            "Pokemon - Edicion Zafiro (Spain) (Rev 1)",
        ),
    ]),
    untested(
        "japan",
        "Japan",
        Rom::Cart("AXVJ", 0),
        "Pocket Monsters - Ruby (Japan)",
    )
    .also(&[
        (
            Rom::Cart("AXVJ", 1),
            "Pocket Monsters - Ruby (Japan) (Rev 1)",
        ),
        (Rom::Cart("AXPJ", 0), "Pocket Monsters - Sapphire (Japan)"),
        (
            Rom::Cart("AXPJ", 1),
            "Pocket Monsters - Sapphire (Japan) (Rev 1)",
        ),
    ]),
];

static EMERALD_RELEASES: [Release; 4] = [
    tested(
        "usa",
        "USA, Europe",
        Rom::Cart("BPEE", 0),
        "Pokemon - Emerald Version (USA, Europe)",
    ),
    tested(
        "france",
        "France",
        Rom::Cart("BPEF", 0),
        "Pokemon - Version Emeraude (France)",
    ),
    loaded(
        "loaded",
        "Germany, Italy, Spain",
        Rom::Cart("BPED", 0),
        "Pokemon - Smaragd-Edition (Germany)",
    )
    .also(&[
        (Rom::Cart("BPEI", 0), "Pokemon - Versione Smeraldo (Italy)"),
        (Rom::Cart("BPES", 0), "Pokemon - Edicion Esmeralda (Spain)"),
    ]),
    untested(
        "japan",
        "Japan",
        Rom::Cart("BPEJ", 0),
        "Pocket Monsters - Emerald (Japan)",
    ),
];

static FIRERED_LEAFGREEN_RELEASES: [Release; 6] = [
    tested(
        "usa",
        "FireRed, USA, Europe (Rev 0)",
        Rom::Cart("BPRE", 0),
        "Pokemon - FireRed Version (USA, Europe)",
    ),
    tested(
        "france",
        "FireRed, France (Rev 0)",
        Rom::Cart("BPRF", 0),
        "Pokemon - Version Rouge Feu (France)",
    ),
    loaded(
        "loaded",
        "FireRed, Germany, Italy, Spain; LeafGreen, USA, Europe (Rev 0)",
        Rom::Cart("BPGE", 0),
        "Pokemon - LeafGreen Version (USA, Europe)",
    )
    .also(&[
        (
            Rom::Cart("BPRD", 0),
            "Pokemon - Feuerrote Edition (Germany)",
        ),
        (
            Rom::Cart("BPRI", 0),
            "Pokemon - Versione Rosso Fuoco (Italy)",
        ),
        (Rom::Cart("BPRS", 0), "Pokemon - Edicion Rojo Fuego (Spain)"),
    ]),
    tested(
        "usa-rev1",
        "FireRed, USA, Europe (Rev 1)",
        Rom::Cart("BPRE", 1),
        "Pokemon - FireRed Version (USA, Europe) (Rev 1)",
    ),
    // Each release's own in-game save, edited like the tested releases':
    // the same bytes changed, checksums repaired, Undo exact.
    same_layout(
        "other",
        "LeafGreen: USA, Europe Rev 1, and other languages",
        Rom::Cart("BPGE", 1),
        "Pokemon - LeafGreen Version (USA, Europe) (Rev 1)",
    )
    .also(&[
        (
            Rom::Cart("BPGD", 0),
            "Pokemon - Blattgruene Edition (Germany)",
        ),
        (
            Rom::Cart("BPGF", 0),
            "Pokemon - Version Vert Feuille (France)",
        ),
        (
            Rom::Cart("BPGI", 0),
            "Pokemon - Versione Verde Foglia (Italy)",
        ),
        (Rom::Cart("BPGS", 0), "Pokemon - Edicion Verde Hoja (Spain)"),
    ]),
    // The Japanese game does not take the western save for a save at all.
    unsupported(
        "japan",
        "Japan",
        Rom::Cart("BPRJ", 0),
        "Pocket Monsters - FireRed (Japan)",
    )
    .also(&[
        (
            Rom::Cart("BPRJ", 1),
            "Pocket Monsters - FireRed (Japan) (Rev 1)",
        ),
        (Rom::Cart("BPGJ", 0), "Pocket Monsters - LeafGreen (Japan)"),
        (
            Rom::Cart("BPGJ", 1),
            "Pocket Monsters - LeafGreen (Japan) (Rev 1)",
        ),
    ])
    .when(|_| false),
];

pub(super) struct Gen3 {
    releases: &'static [Release],
    info: FormatInfo,
    /// Used bytes of sections 0 and 4 (the others are the same in every game).
    size0: usize,
    size4: usize,
    /// Offset of the 32-bit key in section 0, if the game has one.
    key: Option<usize>,
    /// Offset of the money in section 1 (coins follow it).
    money: usize,
    /// Offset of the party count in section 1.
    party: usize,
    /// Bit number, in block 1, of the first of eight badge flags.
    badges: usize,
    /// Bag pockets in block 1: name, offset, slots. Key items are left alone.
    pockets: &'static [(&'static str, usize, usize)],
    pocket_max: u64,
    /// Fields whose edits were not seen in the game.
    unseen: &'static [&'static str],
    /// What section 0 holds at 0xAC: the cheap discriminator.
    code: Code,
}

enum Code {
    Zero,
    One,
    Key,
}

pub(super) static RUBY_SAPPHIRE: Gen3 = Gen3 {
    releases: &RUBY_SAPPHIRE_RELEASES,
    info: FormatInfo {
        id: "pokemon-ruby-sapphire",
        game: "Pokémon Ruby / Sapphire",
        platform: "Game Boy Advance",
        notes: "International versions. The newest of the two save slots is edited.",
    },
    size0: 0x890,
    size4: 0xC40,
    key: None,
    money: 0x490,
    party: 0x234,
    badges: 0x1320 * 8 + 7,
    pockets: &[
        ("Items", 0x560, 20),
        ("Poké Balls", 0x600, 16),
        ("TMs & HMs", 0x640, 64),
        ("Berries", 0x740, 46),
    ],
    pocket_max: 99,
    unseen: &["coins", "bag.1.*", "bag.2.*", "bag.3.*", "party.*.hp"],
    code: Code::Zero,
};

pub(super) static EMERALD: Gen3 = Gen3 {
    releases: &EMERALD_RELEASES,
    info: FormatInfo {
        id: "pokemon-emerald",
        game: "Pokémon Emerald",
        platform: "Game Boy Advance",
        notes: "International versions. The newest of the two save slots is edited.",
    },
    size0: 0xF2C,
    size4: 0xF08,
    key: Some(0xAC),
    money: 0x490,
    party: 0x234,
    badges: 0x137C * 8 + 7,
    pockets: &[
        ("Items", 0x560, 30),
        ("Poké Balls", 0x650, 16),
        ("TMs & HMs", 0x690, 64),
        ("Berries", 0x790, 46),
    ],
    pocket_max: 99,
    unseen: &["coins"],
    code: Code::Key,
};

pub(super) static FIRERED_LEAFGREEN: Gen3 = Gen3 {
    releases: &FIRERED_LEAFGREEN_RELEASES,
    info: FormatInfo {
        id: "pokemon-firered-leafgreen",
        game: "Pokémon FireRed / LeafGreen",
        platform: "Game Boy Advance",
        notes: "International versions. The newest of the two save slots is edited.",
    },
    size0: 0xF24,
    size4: 0xEE8,
    key: Some(0xF20),
    money: 0x290,
    party: 0x34,
    badges: 0xFE4 * 8,
    pockets: &[
        ("Items", 0x310, 42),
        ("Poké Balls", 0x430, 13),
        ("TMs & HMs", 0x464, 58),
        ("Berries", 0x54C, 43),
    ],
    pocket_max: 999,
    unseen: &["coins", "bag.1.*", "bag.2.*", "bag.3.*", "party.*.hp"],
    code: Code::One,
};

/// Where each section of the slot the game would load starts in the file.
type Slot = [usize; SECTIONS];

fn section_sum(bytes: &[u8]) -> u16 {
    let sum = bytes
        .chunks_exact(4)
        .fold(0u32, |sum, word| sum.wrapping_add(u32le(word, 0)));
    (sum >> 16).wrapping_add(sum) as u16
}

/// Western letters other than A to Z, by byte. Below 0xA1 the Japanese games
/// keep their kana there.
const LETTERS: [(u8, char); 75] = [
    (0x01, 'À'),
    (0x02, 'Á'),
    (0x03, 'Â'),
    (0x04, 'Ç'),
    (0x05, 'È'),
    (0x06, 'É'),
    (0x07, 'Ê'),
    (0x08, 'Ë'),
    (0x09, 'Ì'),
    (0x0B, 'Î'),
    (0x0C, 'Ï'),
    (0x0D, 'Ò'),
    (0x0E, 'Ó'),
    (0x0F, 'Ô'),
    (0x10, 'Œ'),
    (0x11, 'Ù'),
    (0x12, 'Ú'),
    (0x13, 'Û'),
    (0x14, 'Ñ'),
    (0x15, 'ß'),
    (0x16, 'à'),
    (0x17, 'á'),
    (0x19, 'ç'),
    (0x1A, 'è'),
    (0x1B, 'é'),
    (0x1C, 'ê'),
    (0x1D, 'ë'),
    (0x1E, 'ì'),
    (0x20, 'î'),
    (0x21, 'ï'),
    (0x22, 'ò'),
    (0x23, 'ó'),
    (0x24, 'ô'),
    (0x25, 'œ'),
    (0x26, 'ù'),
    (0x27, 'ú'),
    (0x28, 'û'),
    (0x29, 'ñ'),
    (0x2A, 'º'),
    (0x2B, 'ª'),
    (0x2D, '&'),
    (0x2E, '+'),
    (0x35, '='),
    (0x36, ';'),
    (0x51, '¿'),
    (0x52, '¡'),
    (0x5A, 'Í'),
    (0x5B, '%'),
    (0x5C, '('),
    (0x5D, ')'),
    (0x68, 'â'),
    (0x6F, 'í'),
    (0xAB, '!'),
    (0xAC, '?'),
    (0xAD, '.'),
    (0xAE, '-'),
    (0xAF, '·'),
    (0xB0, '…'),
    (0xB1, '“'),
    (0xB2, '”'),
    (0xB3, '‘'),
    (0xB4, '’'),
    (0xB5, '♂'),
    (0xB6, '♀'),
    (0xB7, '$'),
    (0xB8, ','),
    (0xB9, '×'),
    (0xBA, '/'),
    (0xF0, ':'),
    (0xF1, 'Ä'),
    (0xF2, 'Ö'),
    (0xF3, 'Ü'),
    (0xF4, 'ä'),
    (0xF5, 'ö'),
    (0xF6, 'ü'),
];

fn letter(byte: u8) -> Option<char> {
    Some(match byte {
        0x00 => ' ',
        0xA1..=0xAA => char::from(b'0' + (byte - 0xA1)),
        0xBB..=0xD4 => char::from(b'A' + (byte - 0xBB)),
        0xD5..=0xEE => char::from(b'a' + (byte - 0xD5)),
        _ => LETTERS.iter().find(|(code, _)| *code == byte)?.1,
    })
}

fn text(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|byte| *byte == 0xFF)?;
    bytes[..end].iter().map(|byte| letter(*byte)).collect()
}

fn encode(text: &str) -> Result<Vec<u8>, EditError> {
    let mut out = Vec::new();
    for c in text.chars() {
        let byte = (0..0xFF).find(|byte| letter(*byte) == Some(c));
        out.push(byte.ok_or_else(|| {
            EditError::BadText("use only letters, digits and signs these games have".into())
        })?);
    }
    out.resize(NAME_BYTES, 0xFF);
    Ok(out)
}

impl Gen3 {
    fn used(&self, id: usize) -> usize {
        match id {
            0 => self.size0,
            4 => self.size4,
            13 => 0x7D0,
            _ => PAYLOAD,
        }
    }

    /// A slot whose 14 sections are all present, checksummed and of one save.
    fn slot(&self, save: &[u8], which: usize) -> Option<(u32, Slot)> {
        let mut found: [Option<usize>; SECTIONS] = [None; SECTIONS];
        let mut counter = None;
        for index in 0..SECTIONS {
            let at = (which * SECTIONS + index) * SECTOR;
            let footer = at + FOOTER;
            let id = usize::from(u16le(save, footer));
            if id >= SECTIONS || u32le(save, footer + 4) != SIGNATURE {
                return None;
            }
            let this = u32le(save, footer + 8);
            if *counter.get_or_insert(this) != this
                || section_sum(&save[at..at + self.used(id)]) != u16le(save, footer + 2)
                || found[id].replace(at).is_some()
            {
                return None;
            }
        }
        let counter = counter?;
        // The game reads the slot its counter points at.
        if counter as usize % 2 != which {
            return None;
        }
        let mut slot = [0; SECTIONS];
        for (to, from) in slot.iter_mut().zip(found) {
            *to = from?;
        }
        Some((counter, slot))
    }

    fn active(&self, save: &[u8]) -> Option<Slot> {
        match (self.slot(save, 0), self.slot(save, 1)) {
            (Some((a, first)), Some((b, second))) => {
                let first_newer = match (a, b) {
                    (u32::MAX, 0) => false,
                    (0, u32::MAX) => true,
                    _ => a > b,
                };
                Some(if first_newer { first } else { second })
            }
            (Some((_, slot)), None) | (None, Some((_, slot))) => Some(slot),
            (None, None) => None,
        }
    }

    fn key(&self, save: &[u8], slot: &Slot) -> u32 {
        self.key.map_or(0, |at| u32le(save, slot[0] + at))
    }

    /// File offset of a byte of block 1 (sections 1 to 4 in order).
    fn block1(slot: &Slot, offset: usize) -> usize {
        slot[1 + offset / PAYLOAD] + offset % PAYLOAD
    }

    fn money(&self, save: &[u8], slot: &Slot) -> u32 {
        u32le(save, Self::block1(slot, self.money)) ^ self.key(save, slot)
    }

    fn coins(&self, save: &[u8], slot: &Slot) -> u16 {
        u16le(save, Self::block1(slot, self.money + 4)) ^ self.key(save, slot) as u16
    }

    fn badge(&self, slot: &Slot, index: usize) -> (usize, u32) {
        let bit = self.badges + index;
        (Self::block1(slot, bit / 8), (bit % 8) as u32)
    }

    fn party_count(&self, save: &[u8], slot: &Slot) -> usize {
        u32le(save, Self::block1(slot, self.party)) as usize
    }

    fn mon(&self, slot: &Slot, index: usize) -> usize {
        Self::block1(slot, self.party + 4 + index * 100)
    }

    fn plausible(&self, save: &[u8], slot: &Slot) -> bool {
        let code = u32le(save, slot[0] + 0xAC);
        let code_ok = match self.code {
            Code::Zero => code == 0,
            Code::One => code == 1,
            Code::Key => code > 1,
        };
        code_ok
            // Ruby/Sapphire saves end here; the later games use the space.
            && (self.size0 == 0x890)
                == save[slot[0] + 0x890..slot[0] + 0xF2C].iter().all(|b| *b == 0)
            && self.name_ok(save, slot)
            && save[slot[0] + 0x10] < 60
            && save[slot[0] + 0x11] < 60
            && self.money(save, slot) <= MONEY_MAX
            && self.coins(save, slot) <= COINS_MAX
            && self.party_count(save, slot) <= 6
            && (0..self.party_count(save, slot)).all(|i| self.mon_ok(save, slot, i))
    }

    /// The player's name reads as western text. A name that could also be kana
    /// needs a plain letter, or a first Pokémon hatched in a western game.
    fn name_ok(&self, save: &[u8], slot: &Slot) -> bool {
        let name = &save[slot[0]..slot[0] + NAME_BYTES];
        let end = name.iter().position(|byte| *byte == 0xFF).unwrap_or(0);
        let name = &name[..end];
        let kana = name.iter().any(|byte| (0x01..=0xA0).contains(byte));
        let plain = name.iter().any(|byte| (0xBB..=0xEE).contains(byte));
        let western = (0..self.party_count(save, slot)).take(1).any(|index| {
            let at = self.mon(slot, index);
            // Eggs are marked Japanese everywhere, and not decided by here.
            save[at + 0x13] & 4 == 0 && matches!(save[at + 0x12], 2..=5 | 7)
        });
        !name.is_empty()
            && name.iter().all(|byte| letter(*byte).is_some())
            && (!kana || plain || western)
    }

    /// The Pokémon's own checksum over its encrypted data.
    fn mon_ok(&self, save: &[u8], slot: &Slot, index: usize) -> bool {
        let at = self.mon(slot, index);
        let key = u32le(save, at) ^ u32le(save, at + 4);
        let sum = (0..12).fold(0u16, |sum, i| {
            let word = u32le(save, at + 0x20 + i * 4) ^ key;
            sum.wrapping_add(word as u16)
                .wrapping_add((word >> 16) as u16)
        });
        sum == u16le(save, at + 0x1C)
            && (1..=100).contains(&save[at + 0x54])
            && u16le(save, at + 0x56) <= u16le(save, at + 0x58)
    }
}

impl SaveFormat for Gen3 {
    fn unseen(&self) -> &'static [&'static str] {
        self.unseen
    }

    fn releases(&self) -> &'static [Release] {
        self.releases
    }

    fn info(&self) -> FormatInfo {
        self.info
    }

    fn probe(&self, save: &[u8]) -> Probe {
        if save.len() != SIZE {
            return Probe::No;
        }
        match self.active(save) {
            Some(slot) if self.plausible(save, &slot) => Probe::Valid,
            _ => Probe::No,
        }
    }

    fn fields(&self, save: &[u8]) -> Vec<Field> {
        let Some(slot) = self.active(save) else {
            return Vec::new();
        };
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
        let block2 = slot[0];
        let mut out = vec![
            Field::new(
                "name",
                trainer,
                "Player name",
                FieldKind::Text { max_chars: 7 },
                Value::Text(text(&save[block2..block2 + NAME_BYTES]).unwrap_or_default()),
            ),
            Field::new(
                "gender",
                trainer,
                "Character",
                FieldKind::Choice(&[(0, "Boy"), (1, "Girl")]),
                Value::Number(save[block2 + 8].into()),
            ),
            number(
                "money",
                trainer,
                "Money",
                MONEY_MAX.into(),
                self.money(save, &slot).into(),
            ),
            number(
                "coins",
                trainer,
                "Game Corner coins",
                COINS_MAX.into(),
                self.coins(save, &slot).into(),
            ),
            number(
                "hours",
                trainer,
                "Play time: hours",
                999,
                u16le(save, block2 + 0x0E).into(),
            ),
            number(
                "minutes",
                trainer,
                "Play time: minutes",
                59,
                save[block2 + 0x10].into(),
            ),
        ];
        for index in 0..8 {
            let (at, bit) = self.badge(&slot, index);
            out.push(Field::new(
                format!("badge.{index}"),
                "Badges",
                format!("Badge {}", index + 1),
                FieldKind::Toggle,
                Value::Toggle(save[at] >> bit & 1 == 1),
            ));
        }
        let low = self.key(save, &slot) as u16;
        for (pocket, (name, offset, slots)) in self.pockets.iter().enumerate() {
            for item in 0..*slots {
                let at = Self::block1(&slot, offset + item * 4);
                if u16le(save, at) == 0 {
                    continue;
                }
                out.push(Field::new(
                    format!("bag.{pocket}.{item}"),
                    &format!("Bag: {name}"),
                    format!("Slot {} (item {}) quantity", item + 1, u16le(save, at)),
                    FieldKind::Number {
                        min: 1,
                        max: self.pocket_max,
                    },
                    Value::Number((u16le(save, at + 2) ^ low).into()),
                ));
            }
        }
        for index in 0..self.party_count(save, &slot) {
            let at = self.mon(&slot, index);
            let group = format!("Party {}", index + 1);
            out.push(Field::new(
                format!("party.{index}.level"),
                &group,
                "Level",
                FieldKind::ReadOnly,
                Value::Number(save[at + 0x54].into()),
            ));
            out.push(number(
                &format!("party.{index}.hp"),
                &group,
                "Current HP",
                u16le(save, at + 0x58).into(),
                u16le(save, at + 0x56).into(),
            ));
        }
        out
    }

    fn write(&self, save: &mut [u8], id: &str, value: &Value) -> Result<(), EditError> {
        let unknown = || EditError::UnknownField(id.to_string());
        let slot = self.active(save).ok_or_else(unknown)?;
        let key = self.key(save, &slot);
        let block2 = slot[0];
        let parts: Vec<&str> = id.split('.').collect();
        match parts.as_slice() {
            ["name"] => {
                let Value::Text(name) = value else {
                    return Err(EditError::WrongType("Player name".into()));
                };
                put(save, block2, &encode(name)?);
            }
            ["gender"] => save[block2 + 8] = number(value)? as u8,
            ["money"] => {
                let raw = number(value)? as u32 ^ key;
                put(save, Self::block1(&slot, self.money), &raw.to_le_bytes());
            }
            ["coins"] => {
                let raw = number(value)? as u16 ^ key as u16;
                put(
                    save,
                    Self::block1(&slot, self.money + 4),
                    &raw.to_le_bytes(),
                );
            }
            ["hours"] => put(save, block2 + 0x0E, &(number(value)? as u16).to_le_bytes()),
            ["minutes"] => save[block2 + 0x10] = number(value)? as u8,
            ["badge", index] => {
                let index = index.parse().map_err(|_| unknown())?;
                let (at, bit) = self.badge(&slot, index);
                set_bit(&mut save[at], bit, number(value)? != 0);
            }
            ["bag", pocket, item] => {
                let pocket: usize = pocket.parse().map_err(|_| unknown())?;
                let item: usize = item.parse().map_err(|_| unknown())?;
                let (_, offset, _) = self.pockets.get(pocket).ok_or_else(unknown)?;
                let at = Self::block1(&slot, offset + item * 4 + 2);
                put(
                    save,
                    at,
                    &(number(value)? as u16 ^ key as u16).to_le_bytes(),
                );
            }
            ["party", index, "hp"] => {
                let index = index.parse().map_err(|_| unknown())?;
                let at = self.mon(&slot, index) + 0x56;
                put(save, at, &(number(value)? as u16).to_le_bytes());
            }
            _ => return Err(unknown()),
        }
        Ok(())
    }

    fn checksums(&self, save: &[u8]) -> Vec<Checksum> {
        let Some(slot) = self.active(save) else {
            return Vec::new();
        };
        slot.into_iter()
            .enumerate()
            .map(|(section, at)| Checksum {
                name: format!("Section {section}"),
                stored: u16le(save, at + FOOTER + 2).into(),
                expected: section_sum(&save[at..at + self.used(section)]).into(),
            })
            .collect()
    }

    /// Only the slot that was in use when the save was opened. A damaged
    /// older slot must never be made to look valid.
    fn repair(&self, original: &[u8], save: &mut [u8]) {
        let Some(slot) = self.active(original) else {
            return;
        };
        for (section, at) in slot.into_iter().enumerate() {
            let sum = section_sum(&save[at..at + self.used(section)]);
            put(save, at + FOOTER + 2, &sum.to_le_bytes());
        }
    }

    fn editable(&self, save: &[u8]) -> Vec<Range<usize>> {
        self.active(save)
            .into_iter()
            .flatten()
            // Not the footer: its id, signature and counter choose the slot.
            .flat_map(|at| [at..at + FOOTER, at + FOOTER + 2..at + FOOTER + 4])
            .collect()
    }

    fn same_layout(&self, original: &[u8], next: &[u8]) -> bool {
        self.active(original) == self.active(next)
    }
}
