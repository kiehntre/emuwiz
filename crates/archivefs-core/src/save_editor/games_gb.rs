//! Game Boy and Game Boy Color games. Each marker, checksum and second copy
//! was checked against saves the games themselves wrote.
//!
//! Field tables ported from game-tools-collection (see
//! `docs/THIRD_PARTY_NOTICES.md`).

use super::definition::*;
use super::release::{Code, untested};
use super::{FormatInfo, u16le};

// --- The Legend of Zelda: Oracle of Ages and Oracle of Seasons -------------

const ORACLE_FILE: usize = 0x550;
/// A file is `ORACLE_FILE` bytes, checksum first, at this offset from the
/// file's base; offsets below are relative to the base.
const ORACLE_START: usize = 0x10;
/// Where the second copy of the first file begins.
const ORACLE_COPY: usize = 0x1000;

fn oracle_slots(view: &[u8], marker: &[u8; 8]) -> Vec<Slot> {
    (0..3)
        .map(|file| (file, file * ORACLE_FILE))
        .filter(|(_, at)| &view[at + 0x12..at + 0x1A] == marker)
        .map(|(file, at)| Slot {
            key: format!("file{}", file + 1),
            name: format!("File {}", file + 1),
            base: at,
            range: at + ORACLE_START..at + ORACLE_START + ORACLE_FILE,
        })
        .collect()
}

fn oracle_sums(view: &[u8], slot: &Slot) -> Vec<Sum> {
    let data = &view[slot.base + 0x12..slot.base + ORACLE_START + ORACLE_FILE];
    let words = data.chunks_exact(2);
    let sum = words.fold(0u16, |sum, word| sum.wrapping_add(u16le(word, 0)));
    vec![Sum::new(
        "checksum",
        slot.base + ORACLE_START,
        &sum.to_le_bytes(),
    )]
}

fn oracle_copies(slot: &Slot) -> Vec<Copy> {
    vec![Copy {
        from: slot.range.clone(),
        to: slot.base + ORACLE_COPY,
    }]
}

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

/// Every value, until it has been seen in the game.
const ORACLE_UNSEEN: &[&str] = &[
    "file*.max-health",
    "file*.health",
    "file*.rupees",
    "file*.ore",
    "file*.bombs",
    "file*.ember",
    "file*.scent",
    "file*.pegasus",
    "file*.gale",
    "file*.mystery",
];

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
    slots: |view| oracle_slots(view, b"Z21216-0"),
    sums: oracle_sums,
    copies: oracle_copies,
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
        untested(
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
    slots: |view| oracle_slots(view, b"Z11216-0"),
    sums: oracle_sums,
    copies: oracle_copies,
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
        untested(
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
