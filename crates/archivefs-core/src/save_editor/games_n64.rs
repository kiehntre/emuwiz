//! Nintendo 64 games. Each marker, checksum and second copy was checked
//! against saves the games themselves wrote.
//!
//! Field tables ported from game-tools-collection (see
//! `docs/THIRD_PARTY_NOTICES.md`); layout facts for the second copies from
//! the sm64, oot, mm and mk64 decompilation projects (facts only).

use super::definition::*;
use super::release::{Code, loaded, tested, unsupported};
use super::{FormatInfo, u16be};

// --- Super Mario 64 -------------------------------------------------------

const SM64_FILE: usize = 0x70;
const SM64_COPY: usize = 0x38;

fn byte_sum(bytes: &[u8]) -> u16 {
    bytes
        .iter()
        .fold(0, |sum: u16, byte| sum.wrapping_add((*byte).into()))
}

fn sm64_slots(view: &[u8]) -> Vec<Slot> {
    let marked = |at: usize| &view[at + 0x34..at + 0x36] == b"DA";
    if &view[0x1DC..0x1DE] != b"HI" || !(0..4).all(|file| marked(file * SM64_FILE)) {
        return Vec::new();
    }
    (0..4)
        .map(|file| (file, file * SM64_FILE))
        .filter(|(_, at)| view[at + 0xB] & 1 != 0)
        .map(|(file, at)| Slot {
            key: format!("file{}", file + 1),
            name: format!("Mario {}", ["A", "B", "C", "D"][file]),
            base: at,
            range: at..at + SM64_COPY,
        })
        .collect()
}

fn sm64_sums(view: &[u8], slot: &Slot) -> Vec<Sum> {
    let sum = byte_sum(&view[slot.base..slot.base + 0x36]);
    vec![Sum::new("checksum", slot.base + 0x36, &sum.to_be_bytes())]
}

fn sm64_copies(slot: &Slot) -> Vec<Copy> {
    vec![Copy {
        from: slot.range.clone(),
        to: slot.base + SM64_COPY,
    }]
}

const SM64_CASTLE: &[Item] = &[
    flag(
        "toad-hazy-maze-cave-room",
        "Star from Toad (Hazy Maze Cave Room)",
        0x8,
        0,
    ),
    flag("toad-gallery", "Star from Toad (Gallery)", 0x8, 1),
    flag("toad-clock-room", "Star from Toad (Clock Room)", 0x8, 2),
    flag("mips-1", "Star from MIPS (1)", 0x8, 3),
    flag("mips-2", "Star from MIPS (2)", 0x8, 4),
    flag(
        "princess-secret-slide",
        "The Princess's Secret Slide",
        0x1e,
        0,
    ),
    flag(
        "princess-secret-slide-under-21-seconds",
        "The Princess's Secret Slide (under 21 seconds)",
        0x1e,
        1,
    ),
    flag(
        "bowser-in-the-dark-world",
        "Bowser in the Dark World",
        0x1b,
        0,
    ),
    flag("bowser-in-the-fire-sea", "Bowser in the Fire Sea", 0x1c, 0),
    flag("bowser-in-the-sky", "Bowser in the Sky", 0x1d, 0),
    flag(
        "cavern-of-the-metal-cap",
        "Cavern of the Metal Cap",
        0x1f,
        0,
    ),
    flag("tower-of-the-wing-cap", "Tower of the Wing Cap", 0x20, 0),
    flag(
        "vanish-cap-under-the-moat",
        "Vanish Cap Under the Moat",
        0x21,
        0,
    ),
    flag(
        "wing-mario-over-the-rainbow",
        "Wing Mario Over the Rainbow",
        0x22,
        0,
    ),
    flag("the-secret-aquarium", "The Secret Aquarium", 0x23, 0),
    flag("wing-cap-switch", "Wing Cap Switch", 0xb, 1),
    flag("metal-cap-switch", "Metal Cap Switch", 0xb, 2),
    flag("vanish-cap-switch", "Vanish Cap Switch", 0xb, 3),
    flag("moat-drained", "Moat Drained", 0xa, 1),
    flag("basement-key", "Holding the basement key", 0xb, 4),
    flag("gallery-key", "Holding the upstairs key", 0xb, 5),
    flag(
        "key-door-to-basement-open",
        "Key Door to Basement open",
        0xb,
        6,
    ),
    flag(
        "key-door-to-gallery-open",
        "Key Door to upstairs open",
        0xb,
        7,
    ),
];

const SM64_COURSES: &[&str] = &[
    "Bob-omb Battlefield",
    "Whomp's Fortress",
    "Jolly Roger Bay",
    "Cool, Cool Mountain",
    "Big Boo's Haunt",
    "Hazy Maze Cave",
    "Lethal Lava Land",
    "Shifting Sand Land",
    "Dire, Dire Docks",
    "Snowman's Land",
    "Wet-Dry World",
    "Tall, Tall Mountain",
    "Tiny-Huge Island",
    "Tick Tock Clock",
    "Rainbow Ride",
];

pub(super) static SUPER_MARIO_64: Definition = Definition {
    partly: (&[], ""),
    unseen: &[
        "*.wing-cap-switch",
        "*.metal-cap-switch",
        "*.vanish-cap-switch",
        "*.moat-drained",
        "*.basement-key",
        "*.gallery-key",
        "*.key-door-to-basement-open",
        "*.key-door-to-gallery-open",
    ],
    info: FormatInfo {
        id: "n64-super-mario-64",
        game: "Super Mario 64",
        platform: "Nintendo 64",
        notes: "Stars, switches, keys and coin scores of each started file. The castle shows a \
                star total the game counts from these.",
    },
    store: Store::N64Eeprom,
    slots: Slots::Custom(sm64_slots),
    sums: Sums::Custom(sm64_sums),
    copies: Copies::Custom(|_, slot| sm64_copies(slot)),
    sane: any_values,
    refuse: never_refused,
    marker_is_proof: true,
    groups: &[
        group("Castle", SM64_CASTLE),
        Group {
            title: "",
            entries: SM64_COURSES,
            stride: 1,
            present: |_, _, _| true,
            items: &[
                flag("star1", "Star 1", 0xC, 0),
                flag("star2", "Star 2", 0xC, 1),
                flag("star3", "Star 3", 0xC, 2),
                flag("star4", "Star 4", 0xC, 3),
                flag("star5", "Star 5", 0xC, 4),
                flag("star6", "Star 6", 0xC, 5),
                flag("star100", "100 coin star", 0xC, 6),
                count("coins", "Best coin score", 0x25, U8, 255),
            ],
        },
    ],
    releases: &[
        tested("usa", "USA", Code::Cart("NSME", 0), "Super Mario 64 (USA)"),
        tested(
            "europe",
            "Europe",
            Code::Cart("NSMP", 0),
            "Super Mario 64 (Europe) (En,Fr,De)",
        ),
        loaded(
            "japan",
            "Japan",
            Code::Cart("NSMJ", 0),
            "Super Mario 64 (Japan)",
        ),
        loaded(
            "shindou",
            "Japan (Shindou Edition)",
            Code::Cart("NSMJ", 3),
            "Super Mario 64 (Japan) (Rev 3) (Shindou Edition)",
        ),
    ],
};

// --- Mario Kart 64 --------------------------------------------------------

fn mk64_cups(view: &[u8]) -> [u8; 2] {
    let sum = (view[0x180..0x185].iter().zip(0u16..)).fold(0u16, |sum, (byte, index)| {
        sum.wrapping_add((u16::from(*byte) + 1) * (index + 1) + index)
    });
    [sum as u8, (sum as u8).wrapping_add(0x5A)]
}

/// There is no marker: every time trial record must check out.
fn mk64_slots(view: &[u8]) -> Vec<Slot> {
    let trial = |index: usize| {
        let record = &view[index * 0x18..index * 0x18 + 0x18];
        let sum = record[..0x15]
            .iter()
            .enumerate()
            .fold(0u8, |sum, (index, byte)| {
                sum.wrapping_add(byte.wrapping_mul((index % 3) as u8 + 1))
                    .wrapping_add((index / 3) as u8)
            });
        sum == record[0x17] && record[..0x15].iter().any(|byte| *byte != 0)
    };
    if !(0..16).all(trial) {
        return Vec::new();
    }
    vec![Slot {
        key: "gp".into(),
        name: "Mario GP".into(),
        base: 0x180,
        range: 0x180..0x188,
    }]
}

const CUP: Options = &[(0, "None"), (1, "Bronze"), (2, "Silver"), (3, "Gold")];

pub(super) static MARIO_KART_64: Definition = Definition {
    partly: (&[], ""),
    unseen: &[],
    info: FormatInfo {
        id: "n64-mario-kart-64",
        game: "Mario Kart 64",
        platform: "Nintendo 64",
        notes: "The cups won in each class. Time trial records are checked but not edited.",
    },
    store: Store::N64Eeprom,
    slots: Slots::Custom(mk64_slots),
    sums: Sums::Custom(|view, _| vec![Sum::new("cups", 0x186, &mk64_cups(view))]),
    copies: Copies::Custom(|_, _| {
        vec![Copy {
            from: 0x180..0x188,
            to: 0x1F8,
        }]
    }),
    sane: any_values,
    refuse: never_refused,
    marker_is_proof: false,
    groups: &[Group {
        title: "",
        entries: &["50cc", "100cc", "150cc", "Extra"],
        stride: 1,
        present: |_, _, _| true,
        items: &[
            item("mushroom", "Mushroom Cup", 0, bits(0, 2), Kind::Choice(CUP)),
            item("flower", "Flower Cup", 0, bits(2, 2), Kind::Choice(CUP)),
            item("star", "Star Cup", 0, bits(4, 2), Kind::Choice(CUP)),
            item("special", "Special Cup", 0, bits(6, 2), Kind::Choice(CUP)),
        ],
    }],
    releases: &[
        tested("usa", "USA", Code::Cart("NKTE", 0), "Mario Kart 64 (USA)"),
        loaded(
            "europe",
            "Europe",
            Code::Cart("NKTP", 0),
            "Mario Kart 64 (Europe)",
        ),
        loaded(
            "europe-1",
            "Europe (Rev 1)",
            Code::Cart("NKTP", 1),
            "Mario Kart 64 (Europe) (Rev 1)",
        ),
        loaded(
            "japan",
            "Japan",
            Code::Cart("NKTJ", 0),
            "Mario Kart 64 (Japan)",
        ),
        loaded(
            "japan-1",
            "Japan (Rev 1)",
            Code::Cart("NKTJ", 1),
            "Mario Kart 64 (Japan) (Rev 1)",
        ),
    ],
};

// --- Banjo-Kazooie --------------------------------------------------------

const BANJO_SAVE: usize = 0x78;

/// The second word of the checksum Rare's games use. Checked against the sums
/// the game wrote.
fn rare_sum(bytes: &[u8]) -> u32 {
    fn step(byte: u8, state: u64, shift: u32) -> u64 {
        let mixed = (state + (u64::from(byte) << (shift & 15))) & 0x1_FFFF_FFFF;
        let turned = ((mixed << 63) >> 31 | mixed >> 1) ^ ((mixed << 44) >> 32);
        ((turned >> 20) & 0xFFF) ^ turned
    }
    let (mut state, mut sum, mut shift) = (0x1_3108_B3C1, 0, 0);
    for byte in bytes {
        state = step(*byte, state, shift);
        sum ^= state;
        shift += 7;
    }
    for byte in bytes.iter().rev() {
        state = step(*byte, state, shift);
        sum ^= state;
        shift += 3;
    }
    sum as u32
}

/// Four records for three games: the game writes the spare one, then frees
/// the old one.
fn banjo_slots(view: &[u8]) -> Vec<Slot> {
    let mut slots = Vec::new();
    for record in 0..4 {
        let at = record * BANJO_SAVE;
        let name = match (view[at], view[at + 1]) {
            (0x11, 1) => 1,
            (0x11, 3) => 2,
            (0x11, 2) => 3,
            _ => continue,
        };
        slots.push(Slot {
            key: format!("game{name}"),
            name: format!("Game {name}"),
            base: at,
            range: at..at + BANJO_SAVE,
        });
    }
    slots
}

fn banjo_twice(view: &[u8]) -> Option<&'static str> {
    let slots = banjo_slots(view);
    let twice = (slots.iter().enumerate())
        .any(|(index, slot)| slots[..index].iter().any(|other| other.key == slot.key));
    twice.then_some("the same game is stored twice, so EmuWiz cannot tell which one is current")
}

fn held(view: &[u8], at: usize, bit: u32, each: u64) -> u64 {
    (u64::from(view[at] >> bit & 1) + 1) * each
}

pub(super) static BANJO_KAZOOIE: Definition = Definition {
    partly: (&[], ""),
    unseen: &[],
    info: FormatInfo {
        id: "n64-banjo-kazooie",
        game: "Banjo-Kazooie",
        platform: "Nintendo 64",
        notes: "What you carry and what you have earned. Which jiggies, notes and honeycombs \
                were collected where is not changed.",
    },
    store: Store::N64Eeprom,
    slots: Slots::Custom(banjo_slots),
    sums: Sums::Custom(|view, slot| {
        let sum = rare_sum(&view[slot.base..slot.base + 0x74]);
        vec![Sum::new("checksum", slot.base + 0x74, &sum.to_be_bytes())]
    }),
    copies: Copies::None,
    sane: any_values,
    refuse: banjo_twice,
    marker_is_proof: false,
    groups: &[group(
        "Carried",
        &[
            count("jiggies", "Jiggies to spend", 0x69, U8, 100),
            count("tokens", "Mumbo tokens", 0x65, U8, 99),
            item(
                "eggs",
                "Eggs",
                0x66,
                U8,
                Kind::Limited(0, |view, base| held(view, base + 0x57, 6, 100)),
            ),
            item(
                "red",
                "Red feathers",
                0x67,
                U8,
                Kind::Limited(0, |view, base| held(view, base + 0x57, 7, 50)),
            ),
            item(
                "gold",
                "Gold feathers",
                0x68,
                U8,
                Kind::Limited(0, |view, base| held(view, base + 0x58, 0, 10)),
            ),
        ],
    )],
    releases: &[
        tested("usa", "USA", Code::Cart("NBKE", 0), "Banjo-Kazooie (USA)"),
        loaded(
            "usa-1",
            "USA (Rev 1)",
            Code::Cart("NBKE", 1),
            "Banjo-Kazooie (USA) (Rev 1)",
        ),
        loaded(
            "europe",
            "Europe",
            Code::Cart("NBKP", 0),
            "Banjo-Kazooie (Europe) (En,Fr,De)",
        ),
        loaded(
            "japan",
            "Japan",
            Code::Cart("NBKJ", 0),
            "Banjo to Kazooie no Daibouken (Japan)",
        ),
    ],
};

// --- The Legend of Zelda: Ocarina of Time ---------------------------------

const OOT_FILE: usize = 0x1450;
/// From the first file to its second copy.
const OOT_COPY: usize = 0x3CF0;

fn oot_slots(view: &[u8]) -> Vec<Slot> {
    if &view[3..12] != b"\x98\x09\x10\x21ZELDA" {
        return Vec::new();
    }
    (0..3)
        .map(|file| (file, file * OOT_FILE))
        .filter(|(_, at)| &view[at + 0x3C..at + 0x42] == b"ZELDAZ")
        .map(|(file, at)| Slot {
            key: format!("file{}", file + 1),
            name: format!("File {}", file + 1),
            base: at,
            range: at + 0x20..at + 0x20 + OOT_FILE,
        })
        .collect()
}

/// Unused letters of a file name: the European alphabet pads with 0x3E, the
/// other one with 0xDF.
fn oot_pads(view: &[u8], pad: u8) -> bool {
    oot_slots(view).iter().any(|slot| {
        let name = &view[slot.base + 0x44..slot.base + 0x4C];
        name.contains(&pad)
    })
}
fn oot_pal(view: &[u8]) -> bool {
    !oot_pads(view, 0xDF)
}
fn oot_ntsc(view: &[u8]) -> bool {
    !oot_pads(view, 0x3E) || oot_pads(view, 0xDF)
}

fn oot_sums(view: &[u8], slot: &Slot) -> Vec<Sum> {
    let words = view[slot.base + 0x20..slot.base + 0x1372].chunks_exact(2);
    let sum = words.fold(0u16, |sum, word| sum.wrapping_add(u16be(word, 0)));
    vec![Sum::new("checksum", slot.base + 0x1372, &sum.to_be_bytes())]
}

/// Health is stored in sixteenths of a heart.
fn hearts_ok(view: &[u8], capacity: usize, now: usize) -> bool {
    let (capacity, now) = (u16be(view, capacity), u16be(view, now));
    capacity.is_multiple_of(16) && (16..=320).contains(&capacity) && now <= capacity
}

const HAS_MAGIC: Options = &[(0, "None"), (1, "Normal"), (2, "Double")];

/// Sets the facts the game keeps beside the magic level, and empties the
/// part of the meter that is gone.
fn magic_level(view: &mut [u8], level: usize, has: usize, double: usize) {
    let now = view[level];
    view[has] = (now > 0).into();
    view[double] = (now > 1).into();
    view[level + 1] = view[level + 1].min(now.saturating_mul(48));
}

fn magic_max(view: &[u8], level: usize) -> u64 {
    u64::from(view[level].min(2)) * 48
}

fn double_defence(view: &mut [u8], capacity: usize, has: usize, hearts: usize) {
    view[hearts] = match view[has] {
        0 => 0,
        _ => (u16be(view, capacity) / 16) as u8,
    };
}

fn less_health(view: &mut [u8], capacity: usize, now: usize) {
    let most = u64::from(u16be(view, capacity));
    let value = U16BE.get(view, now).min(most);
    U16BE.set(view, now, value);
}

/// How many an upgrade lets Link carry.
fn carried(view: &[u8], upgrades: usize, shift: u32, sizes: &[u64]) -> u64 {
    let level = bits32(shift, 3).get(view, upgrades) as usize;
    sizes.get(level).copied().unwrap_or(0)
}

const WALLETS: &[u64] = &[99, 200, 500];
const FORTY: &[u64] = &[0, 20, 30, 40];
const FIFTY: &[u64] = &[0, 30, 40, 50];
const STICKS: &[u64] = &[0, 10, 20, 30];

fn wallet(view: &[u8], upgrades: usize) -> u64 {
    let level = bits32(12, 2).get(view, upgrades) as usize;
    WALLETS.get(level).copied().unwrap_or(0)
}

fn fit(view: &mut [u8], at: usize, num: Num, most: u64) {
    let value = num.get(view, at).min(most);
    num.set(view, at, value);
}

const WALLET: Options = &[(0, "Child's"), (1, "Adult's"), (2, "Giant's")];
const QUIVER: Options = &[
    (0, "None"),
    (1, "Holds 30"),
    (2, "Holds 40"),
    (3, "Holds 50"),
];
const BOMB_BAG: Options = &[
    (0, "None"),
    (1, "Holds 20"),
    (2, "Holds 30"),
    (3, "Holds 40"),
];
const STICK_BAG: Options = &[
    (0, "None"),
    (1, "Holds 10"),
    (2, "Holds 20"),
    (3, "Holds 30"),
];
const OOT_STRENGTH: Options = &[
    (0, "None"),
    (1, "Goron's Bracelet"),
    (2, "Silver Gauntlets"),
    (3, "Golden Gauntlets"),
];
const OOT_SCALE: Options = &[(0, "None"), (1, "Silver Scale"), (2, "Golden Scale")];
const OOT_BOTTLE: Options = &[
    (0xFF, "None"),
    (0x14, "Empty bottle"),
    (0x15, "Red potion"),
    (0x16, "Green potion"),
    (0x17, "Blue potion"),
    (0x18, "Fairy"),
    (0x19, "Fish"),
    (0x1A, "Lon Lon milk"),
    (0x1B, "Letter"),
    (0x1C, "Blue fire"),
    (0x1D, "Bug"),
    (0x1E, "Big Poe"),
    (0x1F, "Lon Lon milk (half)"),
    (0x20, "Poe"),
];

const OOT_ITEMS: &[Item] = &[
    item("deku-stick", "Deku Stick", 0x94, U8, Kind::Owned(0x0, 0xff)),
    item("deku-nut", "Deku Nut", 0x95, U8, Kind::Owned(0x1, 0xff)),
    item("bomb", "Bomb", 0x96, U8, Kind::Owned(0x2, 0xff)),
    item("fairy-bow", "Fairy Bow", 0x97, U8, Kind::Owned(0x3, 0xff)),
    item("fire-arrow", "Fire Arrow", 0x98, U8, Kind::Owned(0x4, 0xff)),
    item("ice-arrow", "Ice Arrow", 0x9e, U8, Kind::Owned(0xc, 0xff)),
    item(
        "light-arrow",
        "Light Arrow",
        0xa4,
        U8,
        Kind::Owned(0x12, 0xff),
    ),
    item(
        "fairy-slingshot",
        "Fairy Slingshot",
        0x9a,
        U8,
        Kind::Owned(0x6, 0xff),
    ),
    item("bombchu", "Bombchu", 0x9c, U8, Kind::Owned(0x9, 0xff)),
    item("boomerang", "Boomerang", 0xa0, U8, Kind::Owned(0xe, 0xff)),
    item(
        "lens-of-truth",
        "Lens of Truth",
        0xa1,
        U8,
        Kind::Owned(0xf, 0xff),
    ),
    item(
        "magic-beans",
        "Magic Beans",
        0xa2,
        U8,
        Kind::Owned(0x10, 0xff),
    ),
    item(
        "megaton-hammer",
        "Megaton Hammer",
        0xa3,
        U8,
        Kind::Owned(0x11, 0xff),
    ),
    item("dins-fire", "Din's Fire", 0x99, U8, Kind::Owned(0x5, 0xff)),
    item(
        "farores-wind",
        "Farore's Wind",
        0x9f,
        U8,
        Kind::Owned(0xd, 0xff),
    ),
    item(
        "nayrus-love",
        "Nayru's Love",
        0xa5,
        U8,
        Kind::Owned(0x13, 0xff),
    ),
];
const OOT_EQUIPMENT: &[Item] = &[
    flag("kokiri-sword", "Kokiri Sword", 0xbd, 0),
    flag("master-sword", "Master Sword", 0xbd, 1),
    flag("deku-shield", "Deku Shield", 0xbd, 4),
    flag("hylian-shield", "Hylian Shield", 0xbd, 5),
    flag("mirror-shield", "Mirror Shield", 0xbd, 6),
    flag("kokiri-tunic", "Kokiri Tunic", 0xbc, 0),
    flag("goron-tunic", "Goron Tunic", 0xbc, 1),
    flag("zora-tunic", "Zora Tunic", 0xbc, 2),
    flag("kokiri-boots", "Kokiri Boots", 0xbc, 4),
    flag("iron-boots", "Iron Boots", 0xbc, 5),
    flag("hover-boots", "Hover Boots", 0xbc, 6),
];
const OOT_QUEST: &[Item] = &[
    flag("stone-of-agony", "Stone of Agony", 0xc5, 5),
    flag("gerudos-card", "Gerudo's Card", 0xc5, 6),
    flag("kokiris-emerald", "Kokiri's Emerald", 0xc5, 2),
    flag("gorons-ruby", "Goron's Ruby", 0xc5, 3),
    flag("zoras-sapphire", "Zora's Sapphire", 0xc5, 4),
    flag("forest-medallion", "Forest Medallion", 0xc7, 0),
    flag("fire-medallion", "Fire Medallion", 0xc7, 1),
    flag("water-medallion", "Water Medallion", 0xc7, 2),
    flag("spirit-medallion", "Spirit Medallion", 0xc7, 3),
    flag("shadow-medallion", "Shadow Medallion", 0xc7, 4),
    flag("light-medallion", "Light Medallion", 0xc7, 5),
    flag("zeldas-lullaby", "Zelda's Lullaby", 0xc6, 4),
    flag("eponas-song", "Epona's Song", 0xc6, 5),
    flag("sarias-song", "Saria's Song", 0xc6, 6),
    flag("suns-song", "Sun's Song", 0xc6, 7),
    flag("song-of-time", "Song of Time", 0xc5, 0),
    flag("song-of-storms", "Song of Storms", 0xc5, 1),
    flag("minuet-of-forest", "Minuet of Forest", 0xc7, 6),
    flag("bolero-of-fire", "Bolero of Fire", 0xc7, 7),
    flag("serenade-of-water", "Serenade of Water", 0xc6, 0),
    flag("requiem-of-spirit", "Requiem of Spirit", 0xc6, 1),
    flag("nocturne-of-shadow", "Nocturne of Shadow", 0xc6, 2),
    flag("prelude-of-light", "Prelude of Light", 0xc6, 3),
];

const OOT_UPGRADES: usize = 0xC0;

pub(super) static OCARINA_OF_TIME: Definition = Definition {
    partly: (&[], ""),
    unseen: &["*.deaths"],
    info: FormatInfo {
        id: "n64-ocarina-of-time",
        game: "The Legend of Zelda: Ocarina of Time",
        platform: "Nintendo 64",
        notes: "Nintendo 64 cartridge saves. Story and dungeon progress is not changed, so give \
                only what fits where you are.",
    },
    store: Store::N64Sram,
    slots: Slots::Custom(oot_slots),
    sums: Sums::Custom(oot_sums),
    copies: Copies::Custom(|_, slot| {
        vec![Copy {
            from: slot.range.clone(),
            to: slot.range.start + OOT_COPY,
        }]
    }),
    sane: |view, slot| hearts_ok(view, slot.base + 0x4E, slot.base + 0x50),
    refuse: never_refused,
    marker_is_proof: true,
    groups: &[
        group(
            "Link",
            &[
                item(
                    "hearts",
                    "Heart containers",
                    0x4E,
                    HEARTS,
                    Kind::Number(3, 20),
                )
                .then(|view, base| {
                    less_health(view, base + 0x4E, base + 0x50);
                    double_defence(view, base + 0x4E, base + 0x5D, base + 0xEF);
                }),
                item(
                    "health",
                    "Health now (16 per heart)",
                    0x50,
                    U16BE,
                    Kind::Limited(4, |view, base| U16BE.get(view, base + 0x4E)),
                ),
                item(
                    "pieces",
                    "Pieces of Heart",
                    0xC4,
                    bits(4, 4),
                    Kind::Number(0, 3),
                ),
                item("defence", "Double defence", 0x5D, U8, Kind::Owned(1, 0))
                    .then(|view, base| double_defence(view, base + 0x4E, base + 0x5D, base + 0xEF)),
                item("magic-level", "Magic", 0x52, U8, Kind::Choice(HAS_MAGIC))
                    .then(|view, base| magic_level(view, base + 0x52, base + 0x5A, base + 0x5C)),
                item(
                    "magic",
                    "Magic now",
                    0x53,
                    U8,
                    Kind::Limited(0, |view, base| magic_max(view, base + 0x52)),
                ),
                item(
                    "rupees",
                    "Rupees",
                    0x54,
                    U16BE,
                    Kind::Limited(0, |view, base| wallet(view, base + OOT_UPGRADES)),
                ),
                count("deaths", "Times died", 0x42, U16BE, 999),
            ],
        ),
        group(
            "Upgrades",
            &[
                item(
                    "wallet",
                    "Wallet",
                    OOT_UPGRADES,
                    bits32(12, 2),
                    Kind::Choice(WALLET),
                )
                .then(|view, base| {
                    let most = wallet(view, base + OOT_UPGRADES);
                    fit(view, base + 0x54, U16BE, most);
                }),
                item(
                    "quiver",
                    "Quiver",
                    OOT_UPGRADES,
                    bits32(0, 3),
                    Kind::Choice(QUIVER),
                )
                .then(|view, base| {
                    let most = carried(view, base + OOT_UPGRADES, 0, FIFTY);
                    fit(view, base + 0xAF, U8, most);
                }),
                item(
                    "bomb-bag",
                    "Bomb bag",
                    OOT_UPGRADES,
                    bits32(3, 3),
                    Kind::Choice(BOMB_BAG),
                )
                .then(|view, base| {
                    let most = carried(view, base + OOT_UPGRADES, 3, FORTY);
                    fit(view, base + 0xAE, U8, most);
                }),
                item(
                    "strength",
                    "Strength",
                    OOT_UPGRADES,
                    bits32(6, 3),
                    Kind::Choice(OOT_STRENGTH),
                ),
                item(
                    "scale",
                    "Diving scale",
                    OOT_UPGRADES,
                    bits32(9, 3),
                    Kind::Choice(OOT_SCALE),
                ),
                item(
                    "seed-bag",
                    "Deku seed bag",
                    OOT_UPGRADES,
                    bits32(14, 3),
                    Kind::Choice(QUIVER),
                )
                .then(|view, base| {
                    let most = carried(view, base + OOT_UPGRADES, 14, FIFTY);
                    fit(view, base + 0xB2, U8, most);
                }),
                item(
                    "stick-bag",
                    "Deku stick capacity",
                    OOT_UPGRADES,
                    bits32(17, 3),
                    Kind::Choice(STICK_BAG),
                )
                .then(|view, base| {
                    let most = carried(view, base + OOT_UPGRADES, 17, STICKS);
                    fit(view, base + 0xAC, U8, most);
                }),
                item(
                    "nut-bag",
                    "Deku nut capacity",
                    OOT_UPGRADES,
                    bits32(20, 3),
                    Kind::Choice(BOMB_BAG),
                )
                .then(|view, base| {
                    let most = carried(view, base + OOT_UPGRADES, 20, FORTY);
                    fit(view, base + 0xAD, U8, most);
                }),
            ],
        ),
        group(
            "Amounts",
            &[
                item(
                    "sticks",
                    "Deku sticks",
                    0xAC,
                    U8,
                    Kind::Limited(0, |view, base| {
                        carried(view, base + OOT_UPGRADES, 17, STICKS)
                    }),
                ),
                item(
                    "nuts",
                    "Deku nuts",
                    0xAD,
                    U8,
                    Kind::Limited(0, |view, base| {
                        carried(view, base + OOT_UPGRADES, 20, FORTY)
                    }),
                ),
                item(
                    "bombs",
                    "Bombs",
                    0xAE,
                    U8,
                    Kind::Limited(0, |view, base| carried(view, base + OOT_UPGRADES, 3, FORTY)),
                ),
                item(
                    "arrows",
                    "Arrows",
                    0xAF,
                    U8,
                    Kind::Limited(0, |view, base| carried(view, base + OOT_UPGRADES, 0, FIFTY)),
                ),
                item(
                    "seeds",
                    "Deku seeds",
                    0xB2,
                    U8,
                    Kind::Limited(0, |view, base| {
                        carried(view, base + OOT_UPGRADES, 14, FIFTY)
                    }),
                ),
                count("bombchus", "Bombchus", 0xB4, U8, 50),
                count("beans", "Magic beans", 0xBA, U8, 10),
            ],
        ),
        group("Items", OOT_ITEMS),
        group(
            "Bottles",
            &[
                item("bottle1", "Bottle 1", 0xA6, U8, Kind::Choice(OOT_BOTTLE)),
                item("bottle2", "Bottle 2", 0xA7, U8, Kind::Choice(OOT_BOTTLE)),
                item("bottle3", "Bottle 3", 0xA8, U8, Kind::Choice(OOT_BOTTLE)),
                item("bottle4", "Bottle 4", 0xA9, U8, Kind::Choice(OOT_BOTTLE)),
            ],
        ),
        group("Equipment", OOT_EQUIPMENT),
        group("Quest", OOT_QUEST),
    ],
    releases: &[
        loaded(
            "usa",
            "USA",
            Code::Cart("CZLE", 0),
            "Legend of Zelda, The - Ocarina of Time (USA)",
        )
        .when(oot_ntsc),
        loaded(
            "usa-1",
            "USA (Rev 1)",
            Code::Cart("CZLE", 1),
            "Legend of Zelda, The - Ocarina of Time (USA) (Rev 1)",
        )
        .when(oot_ntsc),
        tested(
            "usa-2",
            "USA (Rev 2)",
            Code::Cart("CZLE", 2),
            "Legend of Zelda, The - Ocarina of Time (USA) (Rev 2)",
        )
        .when(oot_ntsc),
        tested(
            "europe",
            "Europe",
            Code::Cart("NZLP", 0),
            "Legend of Zelda, The - Ocarina of Time (Europe) (En,Fr,De)",
        )
        .when(oot_pal),
        loaded(
            "europe-1",
            "Europe (Rev 1)",
            Code::Cart("NZLP", 1),
            "Legend of Zelda, The - Ocarina of Time (Europe) (En,Fr,De) (Rev 1)",
        )
        .when(oot_pal),
        loaded(
            "japan",
            "Japan",
            Code::Cart("CZLJ", 0),
            "Zelda no Densetsu - Toki no Ocarina (Japan)",
        )
        .when(oot_ntsc),
        loaded(
            "japan-1",
            "Japan (Rev 1)",
            Code::Cart("CZLJ", 1),
            "Zelda no Densetsu - Toki no Ocarina (Japan) (Rev 1)",
        )
        .when(oot_ntsc),
        loaded(
            "japan-2",
            "Japan (Rev 2)",
            Code::Cart("CZLJ", 2),
            "Zelda no Densetsu - Toki no Ocarina (Japan) (Rev 2)",
        )
        .when(oot_ntsc),
    ],
};

/// Whole hearts of a big-endian health capacity.
const HEARTS: Num = Num {
    bytes: 2,
    big: true,
    shift: 4,
    bits: 12,
    bcd: false,
};

// --- The Legend of Zelda: Majora's Mask -----------------------------------

const MM_FILE: usize = 0x4000;
const MM_COPY: usize = 0x2000;

fn mm_marked(view: &[u8], at: usize) -> bool {
    &view[at + 0x24..at + 0x2A] == b"ZELDA3"
}

fn mm_slots(view: &[u8]) -> Vec<Slot> {
    if view.len() != 0x2_0000 {
        return Vec::new();
    }
    (0..2)
        .map(|file| (file, file * MM_FILE))
        .filter(|(_, at)| mm_marked(view, *at))
        .map(|(file, at)| Slot {
            key: format!("file{}", file + 1),
            name: format!("File {}", file + 1),
            base: at,
            range: at..at + MM_COPY,
        })
        .collect()
}

fn mm_refuse(view: &[u8]) -> Option<&'static str> {
    if mm_japanese(view) {
        return Some("it is from the Japanese release, which uses another layout");
    }
    if [0x8000, 0x1_0000].iter().any(|at| mm_marked(view, *at)) {
        return Some(
            "it holds an owl statue save, which EmuWiz does not edit. Load it in the game once \
             (that uses the owl save up), then save by playing the Song of Time.",
        );
    }
    None
}

/// The Japanese cartridge keeps its checksum 0x384 bytes later (and its
/// second copy where other releases keep an owl statue save).
fn mm_japanese(view: &[u8]) -> bool {
    mm_slots(view).iter().any(|slot| {
        let sum = byte_sum(&view[slot.base..slot.base + 0x138E]);
        sum != 0 && u16be(view, slot.base + 0x138E) == sum
    })
}

const MM_ITEMS: &[Item] = &[
    item(
        "ocarina-of-time",
        "Ocarina of Time",
        0x70,
        U8,
        Kind::Owned(0x0, 0xff),
    ),
    item("heros-bow", "Hero's Bow", 0x71, U8, Kind::Owned(0x1, 0xff)),
    item("fire-arrow", "Fire Arrow", 0x72, U8, Kind::Owned(0x2, 0xff)),
    item("ice-arrow", "Ice Arrow", 0x73, U8, Kind::Owned(0x3, 0xff)),
    item(
        "light-arrow",
        "Light Arrow",
        0x74,
        U8,
        Kind::Owned(0x4, 0xff),
    ),
    item("bomb", "Bomb", 0x76, U8, Kind::Owned(0x6, 0xff)),
    item("bombchu", "Bombchu", 0x77, U8, Kind::Owned(0x7, 0xff)),
    item("deku-stick", "Deku Stick", 0x78, U8, Kind::Owned(0x8, 0xff)),
    item("deku-nut", "Deku Nut", 0x79, U8, Kind::Owned(0x9, 0xff)),
    item(
        "magic-beans",
        "Magic Beans",
        0x7a,
        U8,
        Kind::Owned(0xa, 0xff),
    ),
    item("powder-keg", "Powder Keg", 0x7c, U8, Kind::Owned(0xc, 0xff)),
    item(
        "pictograph-box",
        "Pictograph Box",
        0x7d,
        U8,
        Kind::Owned(0xd, 0xff),
    ),
    item(
        "lens-of-truth",
        "Lens of Truth",
        0x7e,
        U8,
        Kind::Owned(0xe, 0xff),
    ),
    item("hookshot", "Hookshot", 0x7f, U8, Kind::Owned(0xf, 0xff)),
    item(
        "great-fairys-sword",
        "Great Fairy's Sword",
        0x80,
        U8,
        Kind::Owned(0x10, 0xff),
    ),
];
const MM_MASKS: &[Item] = &[
    item(
        "postmans-hat",
        "Postman's Hat",
        0x88,
        U8,
        Kind::Owned(0x3e, 0xff),
    ),
    item(
        "all-night-mask",
        "All-Night Mask",
        0x89,
        U8,
        Kind::Owned(0x38, 0xff),
    ),
    item(
        "blast-mask",
        "Blast Mask",
        0x8a,
        U8,
        Kind::Owned(0x47, 0xff),
    ),
    item(
        "stone-mask",
        "Stone Mask",
        0x8b,
        U8,
        Kind::Owned(0x45, 0xff),
    ),
    item(
        "great-fairys-mask",
        "Great Fairy's Mask",
        0x8c,
        U8,
        Kind::Owned(0x40, 0xff),
    ),
    item("deku-mask", "Deku Mask", 0x8d, U8, Kind::Owned(0x32, 0xff)),
    item(
        "keaton-mask",
        "Keaton Mask",
        0x8e,
        U8,
        Kind::Owned(0x3a, 0xff),
    ),
    item(
        "bremen-mask",
        "Bremen Mask",
        0x8f,
        U8,
        Kind::Owned(0x46, 0xff),
    ),
    item(
        "bunny-hood",
        "Bunny Hood",
        0x90,
        U8,
        Kind::Owned(0x39, 0xff),
    ),
    item(
        "don-geros-mask",
        "Don Gero's Mask",
        0x91,
        U8,
        Kind::Owned(0x42, 0xff),
    ),
    item(
        "mask-of-scents",
        "Mask of Scents",
        0x92,
        U8,
        Kind::Owned(0x48, 0xff),
    ),
    item(
        "goron-mask",
        "Goron Mask",
        0x93,
        U8,
        Kind::Owned(0x33, 0xff),
    ),
    item(
        "romanis-mask",
        "Romani's Mask",
        0x94,
        U8,
        Kind::Owned(0x3c, 0xff),
    ),
    item(
        "circus-leaders-mask",
        "Circus Leader's Mask",
        0x95,
        U8,
        Kind::Owned(0x3d, 0xff),
    ),
    item(
        "kafeis-mask",
        "Kafei's Mask",
        0x96,
        U8,
        Kind::Owned(0x37, 0xff),
    ),
    item(
        "couples-mask",
        "Couple's Mask",
        0x97,
        U8,
        Kind::Owned(0x3f, 0xff),
    ),
    item(
        "mask-of-truth",
        "Mask of Truth",
        0x98,
        U8,
        Kind::Owned(0x36, 0xff),
    ),
    item("zora-mask", "Zora Mask", 0x99, U8, Kind::Owned(0x34, 0xff)),
    item(
        "kamaros-mask",
        "Kamaro's Mask",
        0x9a,
        U8,
        Kind::Owned(0x43, 0xff),
    ),
    item(
        "gibdo-mask",
        "Gibdo Mask",
        0x9b,
        U8,
        Kind::Owned(0x41, 0xff),
    ),
    item(
        "garos-mask",
        "Garo's Mask",
        0x9c,
        U8,
        Kind::Owned(0x3b, 0xff),
    ),
    item(
        "captains-hat",
        "Captain's Hat",
        0x9d,
        U8,
        Kind::Owned(0x44, 0xff),
    ),
    item(
        "giants-mask",
        "Giant's Mask",
        0x9e,
        U8,
        Kind::Owned(0x49, 0xff),
    ),
    item(
        "fierce-deitys-mask",
        "Fierce Deity's Mask",
        0x9f,
        U8,
        Kind::Owned(0x35, 0xff),
    ),
];
const MM_QUEST: &[Item] = &[
    flag("odolwas-remains", "Odolwa's Remains", 0xbf, 0),
    flag("gohts-remains", "Goht's Remains", 0xbf, 1),
    flag("gyorgs-remains", "Gyorg's Remains", 0xbf, 2),
    flag("twinmolds-remains", "Twinmold's Remains", 0xbf, 3),
    flag("song-of-time", "Song of Time", 0xbe, 4),
    flag("song-of-healing", "Song of Healing", 0xbe, 5),
    flag("eponas-song", "Epona's Song", 0xbe, 6),
    flag("song-of-soaring", "Song of Soaring", 0xbe, 7),
    flag("song-of-storms", "Song of Storms", 0xbd, 0),
    flag("sonata-of-awakening", "Sonata of Awakening", 0xbf, 6),
    flag("lullaby-intro", "Lullaby Intro", 0xbc, 0),
    flag("goron-lullaby", "Goron Lullaby", 0xbf, 7),
    flag("new-wave-bossa-nova", "New Wave Bossa Nova", 0xbe, 0),
    flag("elegy-of-emptiness", "Elegy of Emptiness", 0xbe, 1),
    flag("oath-to-order", "Oath to Order", 0xbe, 2),
    flag("bombers-notebook", "Bombers' Notebook", 0xbd, 2),
];
const MM_OWLS: &[Item] = &[
    flag("great-bay-coast", "Great Bay Coast", 0x47, 0),
    flag("zora-cape", "Zora Cape", 0x47, 1),
    flag("snowhead", "Snowhead", 0x47, 2),
    flag("mountain-village", "Mountain Village", 0x47, 3),
    flag("clock-town", "Clock Town", 0x47, 4),
    flag("milk-road", "Milk Road", 0x47, 5),
    flag("woodfall", "Woodfall", 0x47, 6),
    flag("southern-swamp", "Southern Swamp", 0x47, 7),
    flag("ikana-canyon", "Ikana Canyon", 0x46, 0),
    flag("stone-tower", "Stone Tower", 0x46, 1),
];

const MM_BOTTLE: Options = &[
    (0xFF, "None"),
    (0x12, "Empty bottle"),
    (0x13, "Red potion"),
    (0x14, "Green potion"),
    (0x15, "Blue potion"),
    (0x16, "Fairy"),
    (0x17, "Deku Princess"),
    (0x18, "Milk"),
    (0x19, "Milk (half)"),
    (0x1A, "Fish"),
    (0x1B, "Bug"),
    (0x1C, "Blue fire"),
    (0x1D, "Poe"),
    (0x1E, "Big Poe"),
    (0x1F, "Spring water"),
    (0x20, "Hot spring water"),
    (0x21, "Zora egg"),
    (0x22, "Gold dust"),
    (0x23, "Magical mushroom"),
    (0x24, "Sea horse"),
    (0x25, "Chateau Romani"),
];

const MM_UPGRADES: usize = 0xB8;

pub(super) static MAJORAS_MASK: Definition = Definition {
    partly: (&[], ""),
    unseen: &[
        "*.bank",
        "*.wallet",
        "*.lullaby-intro",
        "*.great-bay-coast",
        "*.zora-cape",
        "*.snowhead",
        "*.mountain-village",
        "*.clock-town",
        "*.milk-road",
        "*.woodfall",
        "*.southern-swamp",
        "*.ikana-canyon",
        "*.stone-tower",
    ],
    info: FormatInfo {
        id: "n64-majoras-mask",
        game: "The Legend of Zelda: Majora's Mask",
        platform: "Nintendo 64",
        notes: "US and European cartridge saves, without an owl statue save. Japanese saves use \
                another layout and are refused.",
    },
    store: Store::N64Flash,
    slots: Slots::Custom(mm_slots),
    sums: Sums::Custom(|view, slot| {
        let sum = byte_sum(&view[slot.base..slot.base + 0x100A]);
        vec![Sum::new("checksum", slot.base + 0x100A, &sum.to_be_bytes())]
    }),
    copies: Copies::Custom(|_, slot| {
        vec![Copy {
            from: slot.range.clone(),
            to: slot.range.start + MM_COPY,
        }]
    }),
    sane: |view, slot| hearts_ok(view, slot.base + 0x34, slot.base + 0x36),
    refuse: mm_refuse,
    marker_is_proof: true,
    groups: &[
        group(
            "Link",
            &[
                item(
                    "hearts",
                    "Heart containers",
                    0x34,
                    HEARTS,
                    Kind::Number(3, 20),
                )
                .then(|view, base| {
                    less_health(view, base + 0x34, base + 0x36);
                    double_defence(view, base + 0x34, base + 0x42, base + 0xD3);
                }),
                item(
                    "health",
                    "Health now (16 per heart)",
                    0x36,
                    U16BE,
                    Kind::Limited(4, |view, base| U16BE.get(view, base + 0x34)),
                ),
                item(
                    "pieces",
                    "Pieces of Heart",
                    0xBC,
                    bits(4, 4),
                    Kind::Number(0, 3),
                ),
                item("defence", "Double defence", 0x42, U8, Kind::Owned(1, 0))
                    .then(|view, base| double_defence(view, base + 0x34, base + 0x42, base + 0xD3)),
                item("magic-level", "Magic", 0x38, U8, Kind::Choice(HAS_MAGIC))
                    .then(|view, base| magic_level(view, base + 0x38, base + 0x40, base + 0x41)),
                item(
                    "magic",
                    "Magic now",
                    0x39,
                    U8,
                    Kind::Limited(0, |view, base| magic_max(view, base + 0x38)),
                ),
                item(
                    "rupees",
                    "Rupees",
                    0x3A,
                    U16BE,
                    Kind::Limited(0, |view, base| wallet(view, base + MM_UPGRADES)),
                ),
                count("bank", "Rupees in the bank", 0xEDE, U16BE, 5000),
            ],
        ),
        group(
            "Upgrades",
            &[
                item(
                    "wallet",
                    "Wallet",
                    MM_UPGRADES,
                    bits32(12, 2),
                    Kind::Choice(WALLET),
                )
                .then(|view, base| {
                    let most = wallet(view, base + MM_UPGRADES);
                    fit(view, base + 0x3A, U16BE, most);
                }),
                item(
                    "quiver",
                    "Quiver",
                    MM_UPGRADES,
                    bits32(0, 3),
                    Kind::Choice(QUIVER),
                )
                .then(|view, base| {
                    let most = carried(view, base + MM_UPGRADES, 0, FIFTY);
                    fit(view, base + 0xA1, U8, most);
                }),
                item(
                    "bomb-bag",
                    "Bomb bag",
                    MM_UPGRADES,
                    bits32(3, 3),
                    Kind::Choice(BOMB_BAG),
                )
                .then(|view, base| {
                    let most = carried(view, base + MM_UPGRADES, 3, FORTY);
                    fit(view, base + 0xA6, U8, most);
                }),
            ],
        ),
        group(
            "Amounts",
            &[
                item(
                    "arrows",
                    "Arrows",
                    0xA1,
                    U8,
                    Kind::Limited(0, |view, base| carried(view, base + MM_UPGRADES, 0, FIFTY)),
                ),
                item(
                    "bombs",
                    "Bombs",
                    0xA6,
                    U8,
                    Kind::Limited(0, |view, base| carried(view, base + MM_UPGRADES, 3, FORTY)),
                ),
                count("bombchus", "Bombchus", 0xA7, U8, 40),
                count("sticks", "Deku sticks", 0xA8, U8, 10),
                count("nuts", "Deku nuts", 0xA9, U8, 20),
                count("beans", "Magic beans", 0xAA, U8, 20),
                count("kegs", "Powder kegs", 0xAC, U8, 1),
            ],
        ),
        group("Items", MM_ITEMS),
        group("Masks", MM_MASKS),
        group(
            "Bottles",
            &[
                item("bottle1", "Bottle 1", 0x82, U8, Kind::Choice(MM_BOTTLE)),
                item("bottle2", "Bottle 2", 0x83, U8, Kind::Choice(MM_BOTTLE)),
                item("bottle3", "Bottle 3", 0x84, U8, Kind::Choice(MM_BOTTLE)),
                item("bottle4", "Bottle 4", 0x85, U8, Kind::Choice(MM_BOTTLE)),
                item("bottle5", "Bottle 5", 0x86, U8, Kind::Choice(MM_BOTTLE)),
                item("bottle6", "Bottle 6", 0x87, U8, Kind::Choice(MM_BOTTLE)),
            ],
        ),
        group("Quest", MM_QUEST),
        group("Owl statues", MM_OWLS),
    ],
    releases: &[
        tested(
            "usa",
            "USA",
            Code::Cart("NZSE", 0),
            "Legend of Zelda, The - Majora's Mask (USA)",
        ),
        tested(
            "europe",
            "Europe",
            Code::Cart("NZSP", 0),
            "Legend of Zelda, The - Majora's Mask (Europe) (En,Fr,De,Es)",
        ),
        loaded(
            "europe-1",
            "Europe (Rev 1)",
            Code::Cart("NZSP", 1),
            "Legend of Zelda, The - Majora's Mask (Europe) (En,Fr,De,Es) (Rev 1)",
        ),
        unsupported(
            "japan",
            "Japan",
            Code::Cart("NZSJ", 0),
            "Zelda no Densetsu - Mujura no Kamen (Japan)",
        )
        .when(mm_japanese),
        unsupported(
            "japan-1",
            "Japan (Rev 1)",
            Code::Cart("NZSJ", 1),
            "Zelda no Densetsu - Mujura no Kamen (Japan) (Rev 1)",
        )
        .when(mm_japanese),
    ],
};
