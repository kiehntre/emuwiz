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

/// Hearts, energy and rupees were seen in both games (USA) after an edit.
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
    at: 0x10,
    over: (0x12, 0x560),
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
        untested(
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
        untested(
            "europe",
            "Europe",
            Code::GameBoy(0xE099),
            "Legend of Zelda, The - Oracle of Seasons (Europe) (En,Fr,De,Es,It)",
        ),
    ],
};

// --- The Legend of Zelda: Link's Awakening, and DX --------------------------

/// Two bytes of decimal digits, highest first.
const AWAKENING_RUPEES: Num = Num {
    big: true,
    ..bcd(2)
};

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

/// Hearts, energy and rupees were seen in both games after an edit.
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
        untested(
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
        untested(
            "other",
            "France and Germany",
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
                Code::GameBoy(0x2D09),
                "Legend of Zelda, The - Link's Awakening DX (Germany) (SGB Enhanced) (GB \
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
