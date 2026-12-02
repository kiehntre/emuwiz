//! Game Boy Advance games. Each marker, checksum and second copy was checked
//! against saves the games themselves wrote.
//!
//! Field tables ported from game-tools-collection (see
//! `docs/THIRD_PARTY_NOTICES.md`).

use super::definition::*;
use super::release::{Code, loaded, tested, untested};
use super::{FormatInfo, u16le, u32le};

// --- The Legend of Zelda: The Minish Cap ----------------------------------

const MINISH_FILE: usize = 0x500;
const MINISH_COPY: usize = 0x1000;

fn minish_slots(view: &[u8]) -> Vec<Slot> {
    // The number after the name depends on the release: the game rejects a
    // save with another one.
    if &view[..30] != b"AGBZELDA:THE MINISH CAP:ZELDA " || !b"35".contains(&view[30]) {
        return Vec::new();
    }
    (0..3)
        .filter(|file| &view[0x34 + 0x10 * file..0x38 + 0x10 * file] == b"3ZCM")
        .map(|file| Slot {
            key: format!("file{}", file + 1),
            name: format!("File {}", file + 1),
            base: file * MINISH_FILE,
            range: 0x80 + file * MINISH_FILE..0x80 + (file + 1) * MINISH_FILE,
        })
        .collect()
}

fn minish_sums(view: &[u8], slot: &Slot) -> Vec<Sum> {
    let words = view[slot.range.clone()].chunks_exact(2);
    let left = (2..=MINISH_FILE as u32).rev().step_by(2);
    let sum = words.zip(left).fold(0xA778u32, |sum, (word, left)| {
        sum.wrapping_add(u32::from(u16le(word, 0)) ^ left)
    });
    let sum = sum.wrapping_neg() << 16 | sum & 0xFFFF;
    let at = 0x30 + 0x10 * (slot.base / MINISH_FILE);
    vec![Sum::new("checksum", at, &sum.to_le_bytes())]
}

fn minish_copies(slot: &Slot) -> Vec<Copy> {
    let header = 0x30 + 0x10 * (slot.base / MINISH_FILE);
    [header..header + 0x10, slot.range.clone()]
        .into_iter()
        .map(|from| Copy {
            to: from.start + MINISH_COPY,
            from,
        })
        .collect()
}

fn minish_wallet(view: &[u8], base: usize) -> u64 {
    [99, 300, 500, 999][usize::from(view[base + 0x128].min(3))]
}
fn minish_bombs(view: &[u8], base: usize) -> u64 {
    [10, 30, 50, 99][usize::from(view[base + 0x12E].min(3))]
}
fn minish_arrows(view: &[u8], base: usize) -> u64 {
    [30, 50, 70, 99][usize::from(view[base + 0x12F].min(3))]
}

fn fit(view: &mut [u8], at: usize, num: Num, most: u64) {
    let value = num.get(view, at).min(most);
    num.set(view, at, value);
}

pub(super) static MINISH_CAP: Definition = Definition {
    partly: (&[], ""),
    unseen: &["*.shells"],
    info: FormatInfo {
        id: "gba-minish-cap",
        game: "The Legend of Zelda: The Minish Cap",
        platform: "Game Boy Advance",
        notes: "Story and dungeon progress is not changed, so give only what fits \
                where you are.",
    },
    store: Store::Swapped8(0x2000),
    slots: Slots::Custom(minish_slots),
    sums: Sums::Custom(minish_sums),
    copies: Copies::Custom(|_, slot| minish_copies(slot)),
    sane: |view, slot| {
        let (max, now) = (view[slot.base + 0x12B], view[slot.base + 0x12A]);
        max.is_multiple_of(8) && (8..=160).contains(&max) && now <= max
    },
    refuse: never_refused,
    marker_is_proof: true,
    groups: &[
        group(
            "Link",
            &[
                item(
                    "hearts",
                    "Heart containers",
                    0x12B,
                    bits(3, 5),
                    Kind::Number(3, 20),
                )
                .then(|view, base| view[base + 0x12A] = view[base + 0x12A].min(view[base + 0x12B])),
                item(
                    "health",
                    "Health now (8 per heart)",
                    0x12A,
                    U8,
                    Kind::Limited(2, |view, base| view[base + 0x12B].into()),
                ),
                count("pieces", "Pieces of Heart", 0x129, U8, 3),
                item(
                    "rupees",
                    "Rupees",
                    0x140,
                    U16,
                    Kind::Limited(0, minish_wallet),
                ),
                count("shells", "Mysterious Shells", 0x142, U16, 999),
            ],
        ),
        group(
            "Upgrades and amounts",
            &[
                item(
                    "wallet",
                    "Wallet",
                    0x128,
                    U8,
                    Kind::Choice(&[
                        (0, "Holds 99"),
                        (1, "Holds 300"),
                        (2, "Holds 500"),
                        (3, "Holds 999"),
                    ]),
                )
                .then(|view, base| {
                    let most = minish_wallet(view, base);
                    fit(view, base + 0x140, U16, most);
                }),
                item(
                    "bomb-bag",
                    "Bomb bag",
                    0x12E,
                    U8,
                    Kind::Choice(&[
                        (0, "Holds 10"),
                        (1, "Holds 30"),
                        (2, "Holds 50"),
                        (3, "Holds 99"),
                    ]),
                )
                .then(|view, base| {
                    let most = minish_bombs(view, base);
                    fit(view, base + 0x12C, U8, most);
                }),
                item("bombs", "Bombs", 0x12C, U8, Kind::Limited(0, minish_bombs)),
                item(
                    "quiver",
                    "Quiver",
                    0x12F,
                    U8,
                    Kind::Choice(&[
                        (0, "Holds 30"),
                        (1, "Holds 50"),
                        (2, "Holds 70"),
                        (3, "Holds 99"),
                    ]),
                )
                .then(|view, base| {
                    let most = minish_arrows(view, base);
                    fit(view, base + 0x12D, U8, most);
                }),
                item(
                    "arrows",
                    "Arrows",
                    0x12D,
                    U8,
                    Kind::Limited(0, minish_arrows),
                ),
            ],
        ),
        group(
            "Items",
            &[
                flag("smiths-sword", "Smith's Sword", 0x172, 2),
                flag("white-sword", "White Sword", 0x172, 4),
                flag("white-sword-2", "White Sword (two elements)", 0x172, 6),
                flag("white-sword-3", "White Sword (three elements)", 0x173, 0),
                flag("four-sword", "Four Sword", 0x173, 4),
                flag("bombs-item", "Bombs", 0x173, 6),
                flag("remote-bombs", "Remote Bombs", 0x174, 0),
                flag("bow", "Bow", 0x174, 2),
                flag("light-arrow", "Light Arrow", 0x174, 4),
                flag("boomerang", "Boomerang", 0x174, 6),
                flag("magical-boomerang", "Magical Boomerang", 0x175, 0),
                flag("small-shield", "Small Shield", 0x175, 2),
                flag("mirror-shield", "Mirror Shield", 0x175, 4),
                flag("flame-lantern", "Flame Lantern", 0x175, 6),
                flag("gust-jar", "Gust Jar", 0x176, 2),
                flag("cane-of-pacci", "Cane of Pacci", 0x176, 4),
                flag("mole-mitts", "Mole Mitts", 0x176, 6),
                flag("rocs-cape", "Roc's Cape", 0x177, 0),
                flag("pegasus-boots", "Pegasus Boots", 0x177, 2),
                flag("ocarina", "Ocarina of Wind", 0x177, 6),
                flag("grip-ring", "Grip Ring", 0x183, 0),
                flag("power-bracelets", "Power Bracelets", 0x183, 2),
                flag("flippers", "Flippers", 0x183, 4),
            ],
        ),
        group(
            "Skills",
            &[
                flag("spin", "Spin Attack", 0x184, 0),
                flag("roll", "Roll Attack", 0x184, 2),
                flag("dash", "Dash Attack", 0x184, 4),
                flag("rock", "Rock Breaker", 0x184, 6),
                flag("beam", "Sword Beam", 0x185, 0),
                flag("great-spin", "Great Spin Attack", 0x185, 2),
                flag("down", "Down Thrust", 0x185, 4),
                flag("peril", "Peril Beam", 0x185, 6),
            ],
        ),
    ],
    releases: &[
        tested(
            "usa",
            "USA",
            Code::Cart("BZME", 0),
            "Legend of Zelda, The - The Minish Cap (USA)",
        )
        .when(|view| view[30] == b'5'),
        tested(
            "europe",
            "Europe",
            Code::Cart("BZMP", 0),
            "Legend of Zelda, The - The Minish Cap (Europe) (En,Fr,De,Es,It)",
        )
        .when(|view| view[30] == b'3'),
        tested(
            "japan",
            "Japan",
            Code::Cart("BZMJ", 0),
            "Zelda no Densetsu - Fushigi no Boushi (Japan)",
        )
        .when(|view| view[30] == b'3'),
    ],
};

// --- Advance Wars ---------------------------------------------------------

const AW_SECTOR: usize = 0x1000;

fn aw_marked(view: &[u8], at: usize) -> bool {
    &view[at..at + 4] == b"wars" && u16le(view, at + 0x50) == 0x0518
}

/// The game writes each save to another sector; the highest count is current.
fn aw_slots(view: &[u8]) -> Vec<Slot> {
    let newest = (0..view.len() / AW_SECTOR)
        .map(|sector| sector * AW_SECTOR)
        .filter(|at| aw_marked(view, *at))
        .max_by_key(|at| u32le(view, at + 8));
    let slot = |at: usize| Slot {
        key: "profile".into(),
        name: "Profile".into(),
        base: at,
        range: at..at + AW_SECTOR,
    };
    newest.map(slot).into_iter().collect()
}

fn aw_refuse(view: &[u8]) -> Option<&'static str> {
    let count = |at: &usize| u32le(view, at + 8);
    let slots = aw_slots(view);
    let newest = slots.first()?.base;
    let same = (0..view.len() / AW_SECTOR)
        .map(|sector| sector * AW_SECTOR)
        .filter(|at| aw_marked(view, *at) && count(at) == count(&newest))
        .count();
    (same > 1).then_some("two saves have the same number, so the current one is not known")
}

fn aw_sum(sector: &[u8]) -> u16 {
    let bytes = sector.iter().enumerate();
    let sum = bytes
        .filter(|(at, _)| !(6..8).contains(at))
        .fold(0xFFu32, |sum, (_, byte)| sum + u32::from(*byte));
    (!(sum as u16) << 8) | sum as u16 & 0xFF
}

pub(super) static ADVANCE_WARS: Definition = Definition {
    partly: (&[], ""),
    unseen: &[],
    info: FormatInfo {
        id: "gba-advance-wars",
        game: "Advance Wars",
        platform: "Game Boy Advance",
        notes: "Battle Maps coins and campaign points of the player's profile.",
    },
    store: Store::Plain(0x1_0000),
    slots: Slots::Custom(aw_slots),
    sums: Sums::Custom(|view, slot| {
        let sum = aw_sum(&view[slot.range.clone()]);
        vec![Sum::new("checksum", slot.base + 6, &sum.to_le_bytes())]
    }),
    copies: Copies::None,
    sane: any_values,
    refuse: aw_refuse,
    marker_is_proof: true,
    groups: &[group(
        "Records",
        &[
            count("coins", "Coins", 0x382, U16, 999),
            count("campaign", "Campaign points", 0x41E, U16, 999),
            count("advance", "Advance Campaign points", 0x420, U16, 999),
        ],
    )],
    // The game keeps its coins screen behind a long tutorial, so no edited
    // value has been seen in it yet.
    releases: &[
        untested("usa", "USA", Code::Cart("AWRE", 0), "Advance Wars (USA)"),
        untested(
            "usa-1",
            "USA (Rev 1)",
            Code::Cart("AWRE", 1),
            "Advance Wars (USA) (Rev 1)",
        ),
        untested(
            "europe",
            "Europe",
            Code::Cart("AWRP", 0),
            "Advance Wars (Europe) (En,Fr,De,Es)",
        ),
    ],
};

// --- Golden Sun and Golden Sun: The Lost Age ------------------------------

const CAMELOT: &[u8] = b"CAMELOT";
const SUN_SECTOR: usize = 0x1000;

fn sun_slot(file: usize, at: usize, len: usize) -> Slot {
    Slot {
        key: format!("file{}", file + 1),
        name: format!("File {}", file + 1),
        base: at,
        range: at..at + len,
    }
}

fn sun_good(view: &[u8], at: usize, len: usize) -> bool {
    u16le(view, at + 8) == sun_sum(&view[at..at + len])
}

fn sun_sum(save: &[u8]) -> u16 {
    save[0x10..]
        .iter()
        .fold(0, |sum: u16, byte| sum.wrapping_add((*byte).into()))
}

/// Sixteen sectors: 0 to 2 are the files, 3 to 5 their second parts.
fn sun1_slots(view: &[u8]) -> Vec<Slot> {
    (0..16)
        .map(|sector| sector * SUN_SECTOR)
        .filter(|at| &view[*at..at + 7] == CAMELOT && view[at + 7] < 3)
        .filter(|at| sun_good(view, *at, SUN_SECTOR))
        .map(|at| sun_slot(view[at + 7].into(), at, SUN_SECTOR))
        .collect()
}

/// Five places of three sectors; a file is all three.
fn sun2_slots(view: &[u8]) -> Vec<Slot> {
    (0..5)
        .map(|place| place * 3 * SUN_SECTOR)
        .filter(|at| &view[*at..at + 7] == CAMELOT && view[at + 7] < 3)
        .filter(|at| sun_good(view, *at, 3 * SUN_SECTOR))
        .map(|at| sun_slot(view[at + 7].into(), at, 3 * SUN_SECTOR))
        .collect()
}

fn sun_twice(slots: &[Slot]) -> Option<&'static str> {
    let twice = (slots.iter().enumerate())
        .any(|(index, slot)| slots[..index].iter().any(|other| other.key == slot.key));
    twice.then_some("the same file is stored twice, so EmuWiz cannot tell which one is current")
}

/// Gold is shown on the file menu from a second place.
const SUN_GOLD: Item = count("gold", "Coins", 0x260, U32, 999_999)
    .then(|view, base| view.copy_within(base + 0x260..base + 0x264, base + 0x24));

/// `at` is where the first character's record starts.
macro_rules! sun_party {
    ($at:expr, $names:expr) => {
        Group {
            title: "",
            entries: $names,
            stride: 0x14C,
            present: |view, slot, who| view[slot.base + 0x50] >> who & 1 != 0,
            items: &[
                item("level", "Level", $at + 0xF, U8, Kind::Shown),
                item(
                    "max-hp",
                    "Most HP (until worked out again)",
                    $at + 0x34,
                    U16,
                    Kind::Number(1, 1999),
                )
                .then(|view, base| {
                    let most = U16.get(view, base + $at + 0x34);
                    fit(view, base + $at + 0x38, U16, most);
                }),
                item(
                    "hp",
                    "HP now (until worked out again)",
                    $at + 0x38,
                    U16,
                    Kind::Limited(0, |view, base| U16.get(view, base + $at + 0x34)),
                ),
                count(
                    "max-pp",
                    "Most PP (until worked out again)",
                    $at + 0x36,
                    U16,
                    1999,
                )
                .then(|view, base| {
                    let most = U16.get(view, base + $at + 0x36);
                    fit(view, base + $at + 0x3A, U16, most);
                }),
                item(
                    "pp",
                    "PP now (until worked out again)",
                    $at + 0x3A,
                    U16,
                    Kind::Limited(0, |view, base| U16.get(view, base + $at + 0x36)),
                ),
                item("base-hp", "Base HP", $at + 0x10, U16, Kind::Number(1, 1999)),
                count("base-pp", "Base PP", $at + 0x12, U16, 1999),
                count("attack", "Base attack", $at + 0x18, U16, 999),
                count("defence", "Base defence", $at + 0x1A, U16, 999),
                count("agility", "Base agility", $at + 0x1C, U16, 999),
                count("luck", "Base luck", $at + 0x1E, U8, 99),
            ],
        }
    };
}

/// The status screen showed these once an item was taken off; no battle was
/// fought with them.
const SUN_PARTLY: (&[&str], &str) = (
    &[
        "*.*.base-hp",
        "*.*.base-pp",
        "*.*.attack",
        "*.*.defence",
        "*.*.agility",
        "*.*.luck",
    ],
    "The equipment preview shows the new value at once. The status screen showed it only after an \
     item was taken off, when the game works out the character again. Its effect in battle was \
     not tested.",
);

const SUN_NOTES: &str = "Coins and each party member's health, psynergy and base values. The game \
                         works out health, psynergy, attack, defence, agility and luck from the \
                         base values, and shows the result once equipment, Djinn or level change. \
                         Djinn, items, classes and story progress are not changed.";

pub(super) static GOLDEN_SUN: Definition = Definition {
    partly: SUN_PARTLY,
    unseen: &[],
    info: FormatInfo {
        id: "gba-golden-sun",
        game: "Golden Sun",
        platform: "Game Boy Advance",
        notes: SUN_NOTES,
    },
    store: Store::Plain(0x1_0000),
    slots: Slots::Custom(sun1_slots),
    sums: Sums::Custom(|view, slot| {
        let sum = sun_sum(&view[slot.range.clone()]);
        vec![Sum::new("checksum", slot.base + 8, &sum.to_le_bytes())]
    }),
    copies: Copies::None,
    sane: any_values,
    refuse: |view| sun_twice(&sun1_slots(view)),
    marker_is_proof: false,
    groups: &[
        group("Party", &[SUN_GOLD]),
        sun_party!(0x510, &["Isaac", "Garet", "Ivan", "Mia"]),
    ],
    releases: &[
        tested(
            "usa-europe",
            "USA and Europe (English)",
            Code::Cart("AGSE", 0),
            "Golden Sun (USA, Europe)",
        ),
        loaded(
            "france",
            "France",
            Code::Cart("AGSF", 0),
            "Golden Sun (France)",
        ),
        loaded(
            "germany",
            "Germany",
            Code::Cart("AGSD", 0),
            "Golden Sun (Germany)",
        ),
        loaded(
            "italy",
            "Italy",
            Code::Cart("AGSI", 0),
            "Golden Sun (Italy)",
        ),
        loaded(
            "spain",
            "Spain",
            Code::Cart("AGSS", 0),
            "Golden Sun (Spain)",
        ),
        loaded(
            "japan",
            "Japan",
            Code::Cart("AGSJ", 0),
            "Ougon no Taiyou - Hirakareshi Fuuin (Japan)",
        ),
    ],
};

pub(super) static GOLDEN_SUN_2: Definition = Definition {
    partly: SUN_PARTLY,
    unseen: &[],
    info: FormatInfo {
        id: "gba-golden-sun-lost-age",
        game: "Golden Sun: The Lost Age",
        platform: "Game Boy Advance",
        notes: SUN_NOTES,
    },
    store: Store::Plain(0x1_0000),
    slots: Slots::Custom(sun2_slots),
    sums: Sums::Custom(|view, slot| {
        let sum = sun_sum(&view[slot.range.clone()]);
        vec![Sum::new("checksum", slot.base + 8, &sum.to_le_bytes())]
    }),
    copies: Copies::None,
    sane: any_values,
    refuse: |view| sun_twice(&sun2_slots(view)),
    marker_is_proof: false,
    groups: &[
        group("Party", &[SUN_GOLD]),
        sun_party!(
            0x530,
            &[
                "Isaac", "Garet", "Ivan", "Mia", "Felix", "Jenna", "Sheba", "Piers"
            ]
        ),
    ],
    releases: &[
        tested(
            "usa-europe",
            "USA and Europe (English)",
            Code::Cart("AGFE", 0),
            "Golden Sun - The Lost Age (USA, Europe)",
        ),
        loaded(
            "france",
            "France",
            Code::Cart("AGFF", 0),
            "Golden Sun - L'Age Perdu (France)",
        ),
        loaded(
            "germany",
            "Germany",
            Code::Cart("AGFD", 0),
            "Golden Sun - Die Vergessene Epoche (Germany)",
        ),
        loaded(
            "italy",
            "Italy",
            Code::Cart("AGFI", 0),
            "Golden Sun - L'Era Perduta (Italy)",
        ),
        loaded(
            "spain",
            "Spain",
            Code::Cart("AGFS", 0),
            "Golden Sun - La Edad Perdida (Spain)",
        ),
        loaded(
            "japan",
            "Japan",
            Code::Cart("AGFJ", 0),
            "Ougon no Taiyou - Ushinawareshi Toki (Japan)",
        ),
    ],
};

// --- Castlevania: Aria of Sorrow --------------------------------------------

/// Without a checksum these are what say that the bytes are a save.
fn aria_sane(view: &[u8], slot: &Slot) -> bool {
    let word = |offset: usize| U16.get(view, slot.base + offset);
    let gold = U32.get(view, slot.base + 0x44);
    (1..=99).contains(&view[slot.base + 0x2D])
        && view[slot.base + 0x1AC] == view[slot.base + 0x2D]
        && gold <= 999_999
        && U32.get(view, slot.base + 0x1B4) == gold
        && (1..=9999).contains(&word(0x32))
        && word(0x34) <= 9999
        && (1..=word(0x32)).contains(&word(0x2E))
        && word(0x30) <= word(0x34)
        && (0x36..=0x3C).step_by(2).all(|offset| word(offset) <= 999)
}

pub(super) static ARIA_OF_SORROW: Definition = Definition {
    partly: (&[], ""),
    // Gold and HP were seen in the game (USA and Europe) after an edit.
    unseen: &["file*.mp"],
    info: FormatInfo {
        id: "gba-aria-of-sorrow",
        game: "Castlevania: Aria of Sorrow",
        platform: "GBA",
        notes: "Gold, and the HP and MP of the moment. Levels, souls, equipment and the map are \
                not changed. The game keeps no checksum, so a save is recognised by its marker \
                and by values that agree with each other.",
    },
    store: Store::Plain(0x8000),
    // No checksum: three files of 0x8F8 bytes after the game's name; a used one
    // has a level.
    slots: Slots::Rule(
        SlotRule::files(3, 0x8F8, (0x10, 0x908))
            .file_marker(0, b"CASTLEVANIA2-010")
            .used(0x2D, U8),
    ),
    sums: Sums::None,
    copies: Copies::None,
    sane: aria_sane,
    refuse: never_refused,
    marker_is_proof: true,
    groups: &[group(
        "Soma",
        &[
            count("gold", "Gold", 0x44, U32, 999_999).then(|view, base| {
                let gold = U32.get(view, base + 0x44);
                U32.set(view, base + 0x1B4, gold);
            }),
            item(
                "hp",
                "HP now",
                0x2E,
                U16,
                Kind::Limited(1, |view, base| U16.get(view, base + 0x32)),
            ),
            item(
                "mp",
                "MP now",
                0x30,
                U16,
                Kind::Limited(0, |view, base| U16.get(view, base + 0x34)),
            ),
        ],
    )],
    releases: &[
        tested(
            "usa",
            "USA",
            Code::Cart("A2CE", 0),
            "Castlevania - Aria of Sorrow (USA)",
        ),
        tested(
            "europe",
            "Europe",
            Code::Cart("A2CP", 0),
            "Castlevania - Aria of Sorrow (Europe) (En,Fr,De)",
        ),
        untested(
            "japan",
            "Japan",
            Code::Cart("A2CJ", 0),
            "Castlevania - Akatsuki no Minuet (Japan)",
        ),
    ],
};

// --- Wario Land 4 --------------------------------------------------------------

/// Two slots 0x400 apart; a used one says "AutoSAVE" at 0x100. Each has a
/// second area 0x200 later that the game may leave older.
const WL4_SUMS: Sums = Sums::Rule(&[
    SumRule {
        name: "checksum",
        at: SumAt::Slot(0x110),
        over: (0x100, 0x2E0),
        gap: (0x110, 0x118),
        algorithm: Algorithm::Words32 {
            start: u32::MAX,
            invert: false,
        },
    },
    SumRule {
        name: "inverse checksum",
        at: SumAt::Slot(0x114),
        over: (0x100, 0x2E0),
        gap: (0x110, 0x118),
        algorithm: Algorithm::Words32 {
            start: u32::MAX,
            invert: true,
        },
    },
]);

pub(super) static WARIO_LAND_4: Definition = Definition {
    partly: (&[], ""),
    // Money was seen in the game after an edit.
    unseen: &["file*.medals"],
    info: FormatInfo {
        id: "gba-wario-land-4",
        game: "Wario Land 4",
        platform: "Game Boy Advance",
        notes: "Money and medals. Levels, treasures and the story are not changed.",
    },
    store: Store::Plain(0x8000),
    slots: Slots::Rule(SlotRule::files(2, 0x400, (0x100, 0x2E0)).marker(0x100, b"AutoSAVE")),
    sums: WL4_SUMS,
    copies: Copies::Whole(0x200),
    sane: |view, slot| {
        U32.get(view, slot.base + 0x120) <= 99_999
            && U16.get(view, slot.base + 0x11C) <= 999
            && U8.get(view, slot.base + 0x118) <= 2
    },
    refuse: never_refused,
    marker_is_proof: false,
    groups: &[group(
        "Wario",
        &[
            item("money", "Money (tens)", 0x120, U32, Kind::Number(0, 99_999)),
            count("medals", "Medals", 0x11C, U16, 999),
            item("difficulty", "Difficulty", 0x118, U8, Kind::Shown),
        ],
    )],
    releases: &[
        tested(
            "usa",
            "USA and Europe",
            Code::Cart("AWAE", 0),
            "Wario Land 4 (USA, Europe)",
        ),
        untested(
            "japan",
            "Japan (Wario Land Advance)",
            Code::Cart("AWAJ", 0),
            "Wario Land Advance - Youki no Otakara (Japan)",
        ),
    ],
};
