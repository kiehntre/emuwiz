//! Game Boy and Game Boy Color games. Each marker, checksum and second copy
//! was checked against saves the games themselves wrote.
//!
//! Field tables ported from game-tools-collection (see
//! `docs/THIRD_PARTY_NOTICES.md`).

use super::FormatInfo;
use super::definition::*;
use super::release::{Code, same_layout, tested, untested};

// --- The Legend of Zelda: Oracle of Ages and Oracle of Seasons -------------

/// Where each game keeps what `oracle_sane` and the limits look at.
struct Oracle {
    health: usize,
    rupees: usize,
    bombs: usize,
    seed_level: usize,
    seeds: usize,
}

const AGES: Oracle = Oracle {
    health: 0x10A,
    rupees: 0x10D,
    bombs: 0x110,
    seed_level: 0x114,
    seeds: 0x119,
};
const SEASONS: Oracle = Oracle {
    health: 0x102,
    rupees: 0x105,
    bombs: 0x10A,
    seed_level: 0x10E,
    seeds: 0x115,
};

const fn seed_room(level: u64) -> u64 {
    match level {
        1 => 20,
        2 => 50,
        3 => 99,
        _ => 0,
    }
}

fn oracle_sane(view: &[u8], slot: &Slot, at: &Oracle) -> bool {
    let base = slot.base;
    let byte = |offset: usize| U8.get(view, base + offset);
    let digits = |num: Num, offset: usize| num.digits(view, base + offset);
    let (now, most) = (byte(at.health), byte(at.health + 1));
    let level = byte(at.seed_level);
    let seeds = (0..5).all(|kind| {
        digits(bcd(1), at.seeds + kind)
            && bcd(1).get(view, base + at.seeds + kind) <= seed_room(level)
    });
    (12..=64).contains(&most)
        && most % 4 == 0
        && now <= most
        && digits(bcd(2), at.rupees)
        && bcd(2).get(view, base + at.rupees) <= 999
        && digits(bcd(1), at.bombs)
        && digits(bcd(1), at.bombs + 1)
        && bcd(1).get(view, base + at.bombs) <= bcd(1).get(view, base + at.bombs + 1)
        && level <= 3
        && seeds
}

/// Seeds of a kind the player has not found yet cannot be given.
fn seed_limit<const LEVEL: usize, const FOUND: usize, const KIND: u32>(
    view: &[u8],
    base: usize,
) -> u64 {
    if view[base + FOUND] & 1 << KIND == 0 {
        return 0;
    }
    seed_room(U8.get(view, base + LEVEL))
}

fn health_limit<const HEALTH: usize>(view: &[u8], base: usize) -> u64 {
    U8.get(view, base + HEALTH + 1)
}

/// Less energy than before: the energy now cannot stay above it.
fn health_within<const HEALTH: usize>(view: &mut [u8], base: usize) {
    let most = view[base + HEALTH + 1];
    view[base + HEALTH] = view[base + HEALTH].min(most);
}

fn bomb_limit<const BOMBS: usize>(view: &[u8], base: usize) -> u64 {
    bcd(1).get(view, base + BOMBS + 1)
}

/// Quarters of a heart, as the game counts them.
const HEARTS: Options = &[
    (12, "3 hearts"),
    (16, "4 hearts"),
    (20, "5 hearts"),
    (24, "6 hearts"),
    (28, "7 hearts"),
    (32, "8 hearts"),
    (36, "9 hearts"),
    (40, "10 hearts"),
    (44, "11 hearts"),
    (48, "12 hearts"),
    (52, "13 hearts"),
    (56, "14 hearts"),
    (60, "15 hearts"),
    (64, "16 hearts"),
];

const ORACLE_NOTES: &str = "Hearts, rupees, bombs and seeds. Items, rings, dungeons and the \
                            story are not changed. The second copy the game keeps is updated too.";

/// Hearts, energy and rupees were seen in both games (USA and Europe) after
/// an edit.
const ORACLE_UNSEEN: &[&str] = &[
    "file*.ore",
    "file*.bombs",
    "file*.ember",
    "file*.scent",
    "file*.pegasus",
    "file*.gale",
    "file*.mystery",
];

/// Three files of 0x550 bytes from 0x10, each begun by its checksum and the
/// game's marker, and kept a second time 0xFF0 bytes later.
const fn oracle_slots(marker: &'static [u8]) -> Slots {
    Slots::Rule(SlotRule::files(3, 0x550, (0x10, 0x560)).marker(0x12, marker))
}

const ORACLE_SUMS: Sums = Sums::Rule(&[SumRule {
    name: "checksum",
    at: SumAt::Slot(0x10),
    over: (0x12, 0x560),
    gap: (0, 0),
    algorithm: Algorithm::Words16,
}]);

pub(super) static ORACLE_OF_AGES: Definition = Definition {
    partly: (&[], ""),
    unseen: ORACLE_UNSEEN,
    info: FormatInfo {
        id: "gbc-oracle-of-ages",
        game: "The Legend of Zelda: Oracle of Ages",
        platform: "Game Boy Color",
        notes: ORACLE_NOTES,
    },
    store: Store::Plain(0x2000),
    slots: oracle_slots(b"Z21216-0"),
    sums: ORACLE_SUMS,
    copies: Copies::Whole(0xFF0),
    sane: |view, slot| oracle_sane(view, slot, &AGES),
    refuse: never_refused,
    marker_is_proof: true,
    groups: &[
        group(
            "Link",
            &[
                item("max-health", "Hearts", 0x10B, U8, Kind::Choice(HEARTS))
                    .then(health_within::<{ AGES.health }>),
                item(
                    "health",
                    "Energy now (quarter hearts)",
                    AGES.health,
                    U8,
                    Kind::Limited(1, health_limit::<{ AGES.health }>),
                ),
                count("rupees", "Rupees", AGES.rupees, bcd(2), 999),
                item(
                    "bombs",
                    "Bombs",
                    AGES.bombs,
                    bcd(1),
                    Kind::Limited(0, bomb_limit::<{ AGES.bombs }>),
                ),
            ],
        ),
        group(
            "Seeds",
            &[
                item(
                    "ember",
                    "Ember Seeds",
                    AGES.seeds,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ AGES.seed_level }, 0xFE, 0>),
                ),
                item(
                    "scent",
                    "Scent Seeds",
                    AGES.seeds + 1,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ AGES.seed_level }, 0xFE, 1>),
                ),
                item(
                    "pegasus",
                    "Pegasus Seeds",
                    AGES.seeds + 2,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ AGES.seed_level }, 0xFE, 2>),
                ),
                item(
                    "gale",
                    "Gale Seeds",
                    AGES.seeds + 3,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ AGES.seed_level }, 0xFE, 3>),
                ),
                item(
                    "mystery",
                    "Mystery Seeds",
                    AGES.seeds + 4,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ AGES.seed_level }, 0xFE, 4>),
                ),
            ],
        ),
    ],
    releases: &[
        tested(
            "usa",
            "USA and Australia",
            Code::GameBoy(0xA132),
            "Legend of Zelda, The - Oracle of Ages (USA, Australia)",
        ),
        tested(
            "europe",
            "Europe",
            Code::GameBoy(0xA664),
            "Legend of Zelda, The - Oracle of Ages (Europe) (En,Fr,De,Es,It)",
        ),
    ],
};

pub(super) static ORACLE_OF_SEASONS: Definition = Definition {
    partly: (&[], ""),
    unseen: ORACLE_UNSEEN,
    info: FormatInfo {
        id: "gbc-oracle-of-seasons",
        game: "The Legend of Zelda: Oracle of Seasons",
        platform: "Game Boy Color",
        notes: ORACLE_NOTES,
    },
    store: Store::Plain(0x2000),
    slots: oracle_slots(b"Z11216-0"),
    sums: ORACLE_SUMS,
    copies: Copies::Whole(0xFF0),
    sane: |view, slot| {
        oracle_sane(view, slot, &SEASONS)
            && bcd(2).digits(view, slot.base + 0x107)
            && bcd(2).get(view, slot.base + 0x107) <= 999
    },
    refuse: never_refused,
    marker_is_proof: true,
    groups: &[
        group(
            "Link",
            &[
                item("max-health", "Hearts", 0x103, U8, Kind::Choice(HEARTS))
                    .then(health_within::<{ SEASONS.health }>),
                item(
                    "health",
                    "Energy now (quarter hearts)",
                    SEASONS.health,
                    U8,
                    Kind::Limited(1, health_limit::<{ SEASONS.health }>),
                ),
                count("rupees", "Rupees", SEASONS.rupees, bcd(2), 999),
                count("ore", "Ore Chunks", 0x107, bcd(2), 999),
                item(
                    "bombs",
                    "Bombs",
                    SEASONS.bombs,
                    bcd(1),
                    Kind::Limited(0, bomb_limit::<{ SEASONS.bombs }>),
                ),
            ],
        ),
        group(
            "Seeds",
            &[
                item(
                    "ember",
                    "Ember Seeds",
                    SEASONS.seeds,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ SEASONS.seed_level }, 0xF6, 0>),
                ),
                item(
                    "scent",
                    "Scent Seeds",
                    SEASONS.seeds + 1,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ SEASONS.seed_level }, 0xF6, 1>),
                ),
                item(
                    "pegasus",
                    "Pegasus Seeds",
                    SEASONS.seeds + 2,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ SEASONS.seed_level }, 0xF6, 2>),
                ),
                item(
                    "gale",
                    "Gale Seeds",
                    SEASONS.seeds + 3,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ SEASONS.seed_level }, 0xF6, 3>),
                ),
                item(
                    "mystery",
                    "Mystery Seeds",
                    SEASONS.seeds + 4,
                    bcd(1),
                    Kind::Limited(0, seed_limit::<{ SEASONS.seed_level }, 0xF6, 4>),
                ),
            ],
        ),
    ],
    releases: &[
        tested(
            "usa",
            "USA and Australia",
            Code::GameBoy(0xFE8F),
            "Legend of Zelda, The - Oracle of Seasons (USA, Australia)",
        ),
        tested(
            "europe",
            "Europe",
            Code::GameBoy(0xE099),
            "Legend of Zelda, The - Oracle of Seasons (Europe) (En,Fr,De,Es,It)",
        ),
    ],
};

// --- The Legend of Zelda: Link's Awakening, and DX --------------------------

/// Two bytes of decimal digits, highest first.
const AWAKENING_RUPEES: Num = bcd_be(2);

/// Without a checksum these are what say that the bytes are a save.
fn awakening_sane(view: &[u8], slot: &Slot) -> bool {
    let byte = |offset: usize| u64::from(view[slot.base + offset]);
    (1..=14).contains(&byte(0x460))
        && byte(0x45F) <= byte(0x460) * 8
        && byte(0x461) <= 3
        && AWAKENING_RUPEES.digits(view, slot.base + 0x462)
        && AWAKENING_RUPEES.get(view, slot.base + 0x462) <= 999
}

const AWAKENING_GROUPS: &[Group] = &[group(
    "Link",
    &[
        item("hearts", "Hearts", 0x460, U8, Kind::Number(3, 14)).then(|view, base| {
            let most = U8.get(view, base + 0x460) * 8;
            let now = U8.get(view, base + 0x45F).min(most);
            U8.set(view, base + 0x45F, now);
        }),
        item(
            "health",
            "Energy now (eighths of a heart)",
            0x45F,
            U8,
            Kind::Limited(1, |view, base| U8.get(view, base + 0x460) * 8),
        ),
        count("pieces", "Heart pieces", 0x461, U8, 3),
        count("rupees", "Rupees", 0x462, AWAKENING_RUPEES, 999),
    ],
)];

/// Three files `stride` apart; every place begins with the same five bytes,
/// and a used file has hearts.
const fn awakening_slots(stride: usize) -> Slots {
    Slots::Rule(
        SlotRule::files(3, stride, (0x100, 0x100 + stride))
            .every(0x100, &[1, 3, 5, 7, 9])
            .used(0x460, U8),
    )
}

/// Hearts, energy and rupees were seen in both games (USA and Europe; DX also
/// Germany) after an edit.
const AWAKENING_UNSEEN: &[&str] = &["file*.pieces"];

const AWAKENING_NOTES: &str = "Hearts and rupees. Items, dungeons and the story are not changed. \
                               The game keeps no checksum, so a save is recognised by its markers \
                               and by values that make sense.";

pub(super) static LINKS_AWAKENING: Definition = Definition {
    partly: (&[], ""),
    unseen: AWAKENING_UNSEEN,
    info: FormatInfo {
        id: "gb-links-awakening",
        game: "The Legend of Zelda: Link's Awakening",
        platform: "Game Boy",
        notes: AWAKENING_NOTES,
    },
    store: Store::Plain(0x2000),
    slots: awakening_slots(0x385),
    sums: Sums::None,
    copies: Copies::None,
    sane: awakening_sane,
    refuse: never_refused,
    marker_is_proof: true,
    groups: AWAKENING_GROUPS,
    releases: &[
        tested(
            "usa-rev2",
            "USA and Europe (Rev 2)",
            Code::GameBoy(0x3AEE),
            "Legend of Zelda, The - Link's Awakening (USA, Europe) (Rev 2)",
        ),
        same_layout(
            "usa",
            "USA and Europe (Rev 0 and 1)",
            Code::GameBoy(0x47B7),
            "Legend of Zelda, The - Link's Awakening (USA, Europe)",
        )
        .also(&[(
            Code::GameBoy(0x0DBB),
            "Legend of Zelda, The - Link's Awakening (USA, Europe) (Rev 1)",
        )]),
        // Their own saves pass every check here.
        same_layout(
            "other",
            "Canada, France and Germany",
            Code::GameBoy(0x2728),
            "Legend of Zelda, The - Link's Awakening (Canada)",
        )
        .also(&[
            (
                Code::GameBoy(0x744C),
                "Legend of Zelda, The - Link's Awakening (France)",
            ),
            (
                Code::GameBoy(0x9A48),
                "Legend of Zelda, The - Link's Awakening (Germany)",
            ),
        ]),
    ],
};

pub(super) static LINKS_AWAKENING_DX: Definition = Definition {
    partly: (&[], ""),
    unseen: AWAKENING_UNSEEN,
    info: FormatInfo {
        id: "gbc-links-awakening-dx",
        game: "The Legend of Zelda: Link's Awakening DX",
        platform: "Game Boy Color",
        notes: AWAKENING_NOTES,
    },
    store: Store::Plain(0x8000),
    slots: awakening_slots(0x3AD),
    sums: Sums::None,
    copies: Copies::None,
    sane: awakening_sane,
    refuse: never_refused,
    marker_is_proof: true,
    groups: AWAKENING_GROUPS,
    releases: &[
        tested(
            "usa",
            "USA and Europe",
            Code::GameBoy(0xE3FD),
            "Legend of Zelda, The - Link's Awakening DX (USA, Europe) (SGB Enhanced) (GB \
             Compatible)",
        ),
        same_layout(
            "usa-later",
            "USA and Europe (Rev 1 and 2)",
            Code::GameBoy(0x2735),
            "Legend of Zelda, The - Link's Awakening DX (USA, Europe) (Rev 1) (SGB Enhanced) \
             (GB Compatible)",
        )
        .also(&[(
            Code::GameBoy(0x0135),
            "Legend of Zelda, The - Link's Awakening DX (USA, Europe) (Rev 2) (SGB Enhanced) \
                 (GB Compatible)",
        )]),
        tested(
            "germany",
            "Germany",
            Code::GameBoy(0x2D09),
            "Legend of Zelda, The - Link's Awakening DX (Germany) (SGB Enhanced) (GB Compatible)",
        ),
        // Their own saves pass every check here.
        same_layout(
            "other",
            "France, and Germany (Rev 1)",
            Code::GameBoy(0x1377),
            "Legend of Zelda, The - Link's Awakening DX (France) (SGB Enhanced) (GB Compatible)",
        )
        .also(&[
            (
                Code::GameBoy(0x9836),
                "Legend of Zelda, The - Link's Awakening DX (France) (Rev 1) (SGB Enhanced) (GB \
                 Compatible)",
            ),
            (
                Code::GameBoy(0x8ACE),
                "Legend of Zelda, The - Link's Awakening DX (Germany) (Rev 1) (SGB Enhanced) (GB \
                 Compatible)",
            ),
        ]),
    ],
};

// --- Wario Land: Super Mario Land 3 ----------------------------------------

/// Three slots of 0x20 bytes, 0x40 apart, each kept a second time right
/// after it; their 8-bit checksums are kept together from 0xC0.
const SML3_MARKER: &[u8] = &[0x19, 0x64, 0x39, 0x57];

fn sml3_sane(view: &[u8], slot: &Slot) -> bool {
    let at = |offset: usize| slot.base + offset;
    bcd_be(3).digits(view, at(5))
        && bcd_be(3).get(view, at(5)) <= 99_999
        && bcd(1).digits(view, at(8))
        && bcd(1).digits(view, at(9))
        && bcd(1).digits(view, at(0xD))
        && U8.get(view, at(0xA)) <= 4
}

const SML3_POWER: Options = &[
    (0, "Small Wario"),
    (1, "Wario"),
    (2, "Bull Wario"),
    (3, "Jet Wario"),
    (4, "Dragon Wario"),
];

pub(super) static SUPER_MARIO_LAND_3: Definition = Definition {
    partly: (&[], ""),
    // Hearts and lives were seen in the game after an edit.
    unseen: &["file*.coins", "file*.power", "file*.treasure-*"],
    info: FormatInfo {
        id: "gb-wario-land-super-mario-land-3",
        game: "Wario Land: Super Mario Land 3",
        platform: "Game Boy",
        notes: "Coins, hearts, lives, power-up and treasures. Courses and the story are not \
                changed. The second copy the game keeps is updated too.",
    },
    store: Store::Plain(0x2000),
    slots: Slots::Rule(
        SlotRule::files(3, 0x40, (0, 0x20))
            .every(0, SML3_MARKER)
            .used(0xB, U8),
    ),
    sums: Sums::Rule(&[SumRule {
        name: "checksum",
        at: SumAt::Table {
            start: 0xC0,
            stride: 0x40,
        },
        over: (0, 0x20),
        gap: (0, 0),
        algorithm: Algorithm::Bytes8,
    }]),
    copies: Copies::Whole(0x20),
    sane: sml3_sane,
    refuse: never_refused,
    marker_is_proof: false,
    groups: &[
        group(
            "Wario",
            &[
                count("coins", "Coins", 5, bcd_be(3), 99_999),
                count("hearts", "Hearts", 8, bcd(1), 99),
                count("lives", "Lives", 9, bcd(1), 99),
                item("power", "Power-up", 0xA, U8, Kind::Choice(SML3_POWER)),
            ],
        ),
        group(
            "Treasures",
            &[
                flag("treasure-a", "A: Golden Horn", 0xE, 5),
                flag("treasure-b", "B: Harp", 0xF, 3),
                flag("treasure-c", "C: Crown", 0xE, 1),
                flag("treasure-d", "D: Shield", 0xF, 4),
                flag("treasure-e", "E: Bell", 0xF, 7),
                flag("treasure-f", "F: Lamp", 0xE, 3),
                flag("treasure-g", "G: Crystal Ball", 0xF, 5),
                flag("treasure-h", "H: Chalice", 0xE, 7),
                flag("treasure-i", "I: Dagger", 0xE, 2),
                flag("treasure-j", "J: Axe", 0xF, 6),
                flag("treasure-k", "K: Football", 0xF, 2),
                flag("treasure-l", "L: Idol", 0xF, 1),
                flag("treasure-m", "M: Golden Glove", 0xF, 0),
                flag("treasure-n", "N: Whale", 0xE, 6),
                flag("treasure-o", "O: Diamond Ring", 0xE, 4),
            ],
        ),
    ],
    releases: &[tested(
        "world",
        "World",
        Code::GameBoy(0xF4A5),
        "Wario Land - Super Mario Land 3 (World)",
    )],
};

// --- Wario Land II -----------------------------------------------------------

/// Six sections of 0x200 bytes from 0x400, each begun by a marker and a save
/// count. Sections 0 and 3 hold a short record; the game itself is in 1, 2,
/// 4 and 5, which the game keeps alike. Each section's 16-bit checksum is in
/// a table from 0x1, in the order 0, 3, 1, 4, 2, 5.
const WL2_MARKERS: [[u8; 4]; 3] = [
    [0x05, 0x07, 0x05, 0x12],
    [0x19, 0x64, 0x05, 0x07],
    [0x1A, 0x65, 0x06, 0x08],
];

const fn wl2_section(base: usize) -> usize {
    base / 0x200
}

fn wl2_count(view: &[u8], section: usize) -> u32 {
    let at = 0x404 + section * 0x200;
    u32::from_be_bytes([view[at], view[at + 1], view[at + 2], view[at + 3]])
}

fn wl2_marked(view: &[u8], section: usize) -> bool {
    let at = 0x400 + section * 0x200;
    WL2_MARKERS.iter().any(|marker| view[at..at + 4] == *marker)
}

/// The sections kept alike with `section`.
fn wl2_kin(section: usize) -> &'static [usize] {
    if section.is_multiple_of(3) {
        &[0, 3]
    } else {
        &[1, 2, 4, 5]
    }
}

fn wl2_sum(view: &[u8], section: usize) -> Sum {
    let start = 0x404 + section * 0x200;
    let end = start
        + if section.is_multiple_of(3) {
            0x33
        } else {
            0x33 + 0x126
        };
    let sum = view[start..end]
        .iter()
        .fold(0u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
    let place = [0, 2, 4, 1, 3, 5][section];
    Sum::new("checksum", 1 + place * 2, &sum.to_be_bytes())
}

/// The newest section the game would load (the first on a tie).
fn wl2_slots(view: &[u8]) -> Vec<Slot> {
    let mut best: Option<(usize, u32)> = None;
    for section in [1, 2, 4, 5] {
        let count = wl2_count(view, section);
        // A count of zero is a file never saved to.
        if !wl2_marked(view, section)
            || count == 0
            || count == u32::MAX
            || !wl2_sum(view, section).ok(view)
        {
            continue;
        }
        if best.is_none_or(|(_, most)| count > most) {
            best = Some((section, count));
        }
    }
    let Some((section, _)) = best else {
        return Vec::new();
    };
    let base = section * 0x200;
    vec![Slot {
        key: "save".into(),
        name: "Save".into(),
        base,
        range: base + 0x400..base + 0x600,
    }]
}

pub(super) static WARIO_LAND_II: Definition = Definition {
    partly: (&[], ""),
    // Coins in the stage and in total were seen in the game after an edit.
    unseen: &["save.flagman"],
    info: FormatInfo {
        id: "gb-wario-land-ii",
        game: "Wario Land II",
        platform: "Game Boy and Game Boy Color",
        notes: "Coins and the Flagman D.D. high score. Levels, treasures and picture panels are \
                not changed. The copies the game keeps of its save are updated too.",
    },
    store: Store::Plain(0x8000),
    slots: Slots::Custom(wl2_slots),
    // The section's own checksum, and those of the sections kept alike once
    // they are alike again.
    sums: Sums::Custom(|view, slot| {
        let section = wl2_section(slot.base);
        let own = &view[slot.range.clone()];
        wl2_kin(section)
            .iter()
            .filter(|&&other| {
                let at = 0x400 + other * 0x200;
                other == section || view[at..at + 0x200] == *own
            })
            .map(|&other| wl2_sum(view, other))
            .collect()
    }),
    // The game section's mirror three sections on, and the other game
    // section and its mirror, each only where the game left it alike (a newer
    // save leaves one older; a mirror may never have been written).
    copies: Copies::Custom(|view, slot| {
        let own = &view[slot.range.clone()];
        wl2_kin(wl2_section(slot.base))
            .iter()
            .map(|&other| 0x400 + other * 0x200)
            .filter(|&at| at != slot.range.start && view[at..at + 0x200] == *own)
            .map(|to| Copy {
                from: slot.range.clone(),
                to,
            })
            .collect()
    }),
    sane: |view, slot| {
        let at = |offset: usize| slot.base + offset;
        let decimal = |num: Num, offset: usize, most: u64| {
            num.digits(view, at(offset)) && num.get(view, at(offset)) <= most
        };
        decimal(bcd_be(2), 0x412, 999)
            && decimal(bcd_be(3), 0x40F, 99_999)
            && decimal(bcd_be(2), 0x435, 9999)
    },
    refuse: never_refused,
    marker_is_proof: false,
    groups: &[group(
        "Wario",
        &[
            count("stage-coins", "Coins in the stage", 0x412, bcd_be(2), 999),
            count("coins", "Coins in total", 0x40F, bcd_be(3), 99_999),
            count("flagman", "Flagman D.D. high score", 0x435, bcd_be(2), 9999),
        ],
    )],
    releases: &[
        tested(
            "usa",
            "USA and Europe",
            Code::GameBoy(0x76A1),
            "Wario Land II (USA, Europe) (SGB Enhanced)",
        ),
        same_layout(
            "usa-color",
            "USA and Europe (Game Boy Color)",
            Code::GameBoy(0x24C7),
            "Wario Land II (USA, Europe) (SGB Enhanced) (GB Compatible)",
        ),
        untested(
            "japan",
            "Japan",
            Code::GameBoy(0x968F),
            "Wario Land 2 (Japan) (SGB Enhanced) (GB Compatible)",
        ),
    ],
};

// --- Wario Land 3 --------------------------------------------------------------

/// One save from 0x380, kept again 0x800 bytes later; their 16-bit
/// checksums are at 0x791 and 0x793.
const WL3_POWER: Options = &[
    (0, "None"),
    (1, "Ground Pound"),
    (2, "Swim"),
    (3, "Head Smash"),
    (4, "Throw"),
    (5, "Super Charge"),
    (6, "Super Ground Pound"),
    (7, "Super Jump"),
    (8, "Super Swim"),
    (9, "Super Throw"),
];

fn wl3_sum(view: &[u8], base: usize, at: usize) -> Sum {
    let sum = view[base + 0x384..base + 0x3F0]
        .iter()
        .fold(0u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
    Sum::new("checksum", at, &sum.to_be_bytes())
}

pub(super) static WARIO_LAND_3: Definition = Definition {
    partly: (&[], ""),
    // Coins were seen in the game after an edit.
    unseen: &["file*.power"],
    info: FormatInfo {
        id: "gbc-wario-land-3",
        game: "Wario Land 3",
        platform: "Game Boy Color",
        notes: "Coins and power-ups, from a save made on the world map. Levels, treasures and \
                the story are not changed. The second copy the game keeps is updated too.",
    },
    store: Store::Plain(0x8000),
    slots: Slots::Rule(SlotRule::files(1, 0x800, (0x380, 0x3F0)).marker(0x380, b"war3")),
    // The second copy keeps its own checksum, over its own bytes; every save
    // the game wrote that was tried keeps both right.
    sums: Sums::Custom(|view, _| vec![wl3_sum(view, 0, 0x791), wl3_sum(view, 0x800, 0x793)]),
    copies: Copies::Whole(0x800),
    sane: |view, _| {
        bcd_be(2).digits(view, 0x388)
            && bcd_be(2).get(view, 0x388) <= 999
            && U8.get(view, 0x3C0) <= 9
    },
    refuse: never_refused,
    marker_is_proof: false,
    groups: &[group(
        "Wario",
        &[
            count("coins", "Coins", 0x388, bcd_be(2), 999),
            item("power", "Power-ups", 0x3C0, U8, Kind::Choice(WL3_POWER)),
        ],
    )],
    releases: &[tested(
        "world",
        "World",
        Code::GameBoy(0x7633),
        "Wario Land 3 (World) (En,Ja)",
    )],
};

// --- Pokémon Gold, Silver and Crystal ------------------------------------------

/// Where Gold and Silver, or Crystal, keep what is edited; the save runs
/// from 0x2009 to `end` and its 16-bit checksum is at `sum`. Japanese saves
/// are laid out differently and are not covered.
struct Johto {
    money: usize,
    coins: usize,
    badges: usize,
    sum: usize,
    end: usize,
}

const GOLD_SILVER: Johto = Johto {
    money: 0x23DB,
    coins: 0x23E2,
    badges: 0x23E4,
    sum: 0x2D69,
    end: 0x2D69,
};
const CRYSTAL: Johto = Johto {
    money: 0x23DC,
    coins: 0x23E3,
    badges: 0x23E5,
    sum: 0x2D0D,
    end: 0x2B83,
};

const U24BE: Num = Num { big: true, ..U24 };

/// The player's name: up to seven letters, ended by 0x50 and padded with
/// 0x50 or zero. A Japanese save keeps another name there.
fn johto_name(view: &[u8]) -> bool {
    let name = &view[0x200B..0x2016];
    name.iter()
        .position(|&byte| byte == 0x50)
        .is_some_and(|end| {
            end > 0 && end <= 7 && name[end..].iter().all(|&byte| byte == 0x50 || byte == 0)
        })
}

const fn johto_slots(at: &Johto) -> Slots {
    Slots::Rule(SlotRule::files(1, 0x8000, (0x2009, at.end)).used(0x200B, U8))
}

const fn johto_sums(at: &Johto) -> [SumRule; 1] {
    [SumRule {
        name: "checksum",
        at: SumAt::Slot(at.sum),
        over: (0x2009, at.end),
        gap: (0, 0),
        algorithm: Algorithm::Bytes16 { start: 0 },
    }]
}

const GOLD_SILVER_SUMS: [SumRule; 1] = johto_sums(&GOLD_SILVER);
const CRYSTAL_SUMS: [SumRule; 1] = johto_sums(&CRYSTAL);

fn johto_sane(view: &[u8], at: &Johto) -> bool {
    johto_name(view) && U24BE.get(view, at.money) <= 999_999 && U16BE.get(view, at.coins) <= 9999
}

const JOHTO_UNSEEN: &[&str] = &[
    "file*.coins",
    "file*.zephyr",
    "file*.hive",
    "file*.plain",
    "file*.fog",
    "file*.storm",
    "file*.mineral",
    "file*.glacier",
    "file*.rising",
    "file*.boulder",
    "file*.cascade",
    "file*.thunder",
    "file*.rainbow",
    "file*.soul",
    "file*.marsh",
    "file*.volcano",
    "file*.earth",
];

const JOHTO_NOTES: &str = "Money, casino coins and badges. Pokémon, items and the story are \
                           not changed. Only the main save is changed; the game uses it while its \
                           checksum is right.";

macro_rules! johto_groups {
    ($at:expr) => {
        &[
            group(
                "Trainer",
                &[
                    count("money", "Money", $at.money, U24BE, 999_999),
                    count("coins", "Casino coins", $at.coins, U16BE, 9999),
                ],
            ),
            group(
                "Badges",
                &[
                    flag("zephyr", "Zephyr Badge", $at.badges, 0),
                    flag("hive", "Hive Badge", $at.badges, 1),
                    flag("plain", "Plain Badge", $at.badges, 2),
                    flag("fog", "Fog Badge", $at.badges, 3),
                    flag("storm", "Storm Badge", $at.badges, 5),
                    flag("mineral", "Mineral Badge", $at.badges, 4),
                    flag("glacier", "Glacier Badge", $at.badges, 6),
                    flag("rising", "Rising Badge", $at.badges, 7),
                    flag("boulder", "Boulder Badge", $at.badges + 1, 0),
                    flag("cascade", "Cascade Badge", $at.badges + 1, 1),
                    flag("thunder", "Thunder Badge", $at.badges + 1, 2),
                    flag("rainbow", "Rainbow Badge", $at.badges + 1, 3),
                    flag("soul", "Soul Badge", $at.badges + 1, 4),
                    flag("marsh", "Marsh Badge", $at.badges + 1, 5),
                    flag("volcano", "Volcano Badge", $at.badges + 1, 6),
                    flag("earth", "Earth Badge", $at.badges + 1, 7),
                ],
            ),
        ]
    };
}

pub(super) static POKEMON_GOLD_SILVER: Definition = Definition {
    partly: (&[], ""),
    // Money was seen in the game (English and German) after an edit; the
    // French and Italian saves pass every check here.
    unseen: JOHTO_UNSEEN,
    info: FormatInfo {
        id: "gbc-pokemon-gold-silver",
        game: "Pokémon Gold and Silver",
        platform: "Game Boy Color",
        notes: JOHTO_NOTES,
    },
    store: Store::Trailed(0x8000, GB_CLOCK),
    slots: johto_slots(&GOLD_SILVER),
    sums: Sums::Rule(&GOLD_SILVER_SUMS),
    copies: Copies::None,
    sane: |view, _| johto_sane(view, &GOLD_SILVER),
    refuse: never_refused,
    marker_is_proof: false,
    groups: johto_groups!(GOLD_SILVER),
    releases: &[
        tested(
            "usa",
            "USA and Europe (English)",
            Code::GameBoy(0x682D),
            "Pokemon - Gold Version (USA, Europe) (SGB Enhanced) (GB Compatible)",
        )
        .also(&[(
            Code::GameBoy(0x0DAE),
            "Pokemon - Silver Version (USA, Europe) (SGB Enhanced) (GB Compatible)",
        )]),
        tested(
            "germany",
            "Germany",
            Code::GameBoy(0xDC97),
            "Pokemon - Goldene Edition (Germany) (SGB Enhanced) (GB Compatible)",
        )
        .also(&[(
            Code::GameBoy(0xCD6E),
            "Pokemon - Silberne Edition (Germany) (SGB Enhanced) (GB Compatible)",
        )]),
        same_layout(
            "france-italy",
            "France and Italy",
            Code::GameBoy(0x6FC6),
            "Pokemon - Version Or (France) (SGB Enhanced) (GB Compatible)",
        )
        .also(&[
            (
                Code::GameBoy(0xFB8C),
                "Pokemon - Version Argent (France) (SGB Enhanced) (GB Compatible)",
            ),
            (
                Code::GameBoy(0xCE0C),
                "Pokemon - Versione Oro (Italy) (SGB Enhanced) (GB Compatible)",
            ),
            (
                Code::GameBoy(0x7350),
                "Pokemon - Versione Argento (Italy) (SGB Enhanced) (GB Compatible)",
            ),
        ]),
    ],
};

pub(super) static POKEMON_CRYSTAL: Definition = Definition {
    partly: (&[], ""),
    // Money was seen in the game (English, Rev 1) after an edit; the other
    // releases' own saves pass every check here.
    unseen: JOHTO_UNSEEN,
    info: FormatInfo {
        id: "gbc-pokemon-crystal",
        game: "Pokémon Crystal",
        platform: "Game Boy Color",
        notes: JOHTO_NOTES,
    },
    store: Store::Trailed(0x8000, GB_CLOCK),
    slots: johto_slots(&CRYSTAL),
    sums: Sums::Rule(&CRYSTAL_SUMS),
    copies: Copies::None,
    sane: |view, _| johto_sane(view, &CRYSTAL),
    refuse: never_refused,
    marker_is_proof: false,
    groups: johto_groups!(CRYSTAL),
    releases: &[
        tested(
            "usa",
            "USA and Europe (English, Rev 1)",
            Code::GameBoy(0x18D2),
            "Pokemon - Crystal Version (USA, Europe) (Rev 1)",
        ),
        same_layout(
            "usa-rev0",
            "USA (Rev 0) and Australia",
            Code::GameBoy(0x129F),
            "Pokemon - Crystal Version (USA)",
        )
        .also(&[(
            Code::GameBoy(0xAF7C),
            "Pokemon - Crystal Version (Australia)",
        )]),
        same_layout(
            "other",
            "Germany, France and Italy",
            Code::GameBoy(0x4982),
            "Pokemon - Kristall-Edition (Germany)",
        )
        .also(&[
            (Code::GameBoy(0xF2E2), "Pokemon - Version Cristal (France)"),
            (
                Code::GameBoy(0xDBBA),
                "Pokemon - Versione Cristallo (Italy)",
            ),
        ]),
    ],
};
