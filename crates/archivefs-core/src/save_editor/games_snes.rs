//! Super Nintendo games. Each marker, checksum and second copy was checked
//! against saves the games themselves wrote.
//!
//! Field tables ported from game-tools-collection (see
//! `docs/THIRD_PARTY_NOTICES.md`).

use super::definition::*;
use super::release::{Code, loaded, same_layout, tested, untested};
use super::{FormatInfo, u16le};

// --- Super Metroid --------------------------------------------------------

const METROID_FILE: usize = 0x65C;

fn metroid_slots(view: &[u8]) -> Vec<Slot> {
    let marker = &view[0x1FE0..0x1FEC];
    if marker != b"madadameyohn" && marker != b"supermetroid" {
        return Vec::new();
    }
    (0..3)
        .map(|file| (file, 0x10 + file * METROID_FILE))
        // A slot that was never used or was cleared has no energy.
        .filter(|(_, at)| (1..=1499).contains(&u16le(view, at + 0x22)))
        .map(|(file, at)| Slot {
            key: format!("samus{}", file + 1),
            name: format!("Samus {}", ["A", "B", "C"][file]),
            base: at,
            range: at..at + METROID_FILE,
        })
        .collect()
}

fn metroid_sum_places(view: &[u8], file: usize, at: usize) -> Vec<Sum> {
    let words = view[at..at + METROID_FILE].chunks_exact(2);
    let sum = words.fold(0u16, |sum, word| sum.wrapping_add(u16le(word, 0)));
    let place =
        |name, start: usize, value: u16| Sum::new(name, start + 2 * file, &value.to_le_bytes());
    vec![
        place("checksum", 0, sum),
        place("complement", 8, !sum),
        place("second checksum", 0x1FF0, sum),
        place("second complement", 0x1FF8, !sum),
    ]
}

fn metroid_sane(view: &[u8], slot: &Slot) -> bool {
    let at = |offset: usize| u16le(view, slot.base + offset);
    at(0x20) <= at(0x22)
        && at(0x22) <= 1499
        && at(0x32) <= 400
        && at(0x26) <= 230
        && at(0x2A) <= 50
        && at(0x2E) <= 50
}

/// An item taken away cannot stay switched on.
fn metroid_unequip(view: &mut [u8], base: usize) {
    for byte in [0, 1, 4, 5] {
        view[base + byte] &= view[base + byte + 2];
    }
}

/// These two have no switch in the game's menu: having one is using it.
fn metroid_tools(view: &mut [u8], base: usize) {
    view[base + 1] = view[base + 1] & 0x3F | view[base + 3] & 0xC0;
}

const fn suit(id: &'static str, label: &'static str, at: usize, bit: u32) -> Item {
    flag(id, label, at, bit).then(metroid_unequip)
}

const fn limited(
    id: &'static str,
    label: &'static str,
    at: usize,
    max: fn(&[u8], usize) -> u64,
) -> Item {
    item(id, label, at, U16, Kind::Limited(0, max))
}

/// Offsets here are relative to the file, 0x10 less than in the source.
pub(super) static SUPER_METROID: Definition = Definition {
    partly: (&[], ""),
    unseen: &[],
    info: FormatInfo {
        id: "snes-super-metroid",
        game: "Super Metroid",
        platform: "SNES",
        notes: "Energy, weapons and equipment. The map, doors and collected pickups are not \
                changed.",
    },
    store: Store::Plain(0x2000),
    slots: Slots::Custom(metroid_slots),
    sums: Sums::Custom(|view, slot| {
        let file = (slot.base - 0x10) / METROID_FILE;
        metroid_sum_places(view, file, slot.base)
    }),
    copies: Copies::None,
    sane: metroid_sane,
    refuse: never_refused,
    marker_is_proof: true,
    groups: &[
        group(
            "Samus",
            &[
                item(
                    "max-energy",
                    "Energy capacity",
                    0x22,
                    U16,
                    Kind::Number(99, 1499),
                )
                .then(|view, base| {
                    let most = U16.get(view, base + 0x22);
                    let now = U16.get(view, base + 0x20).min(most);
                    U16.set(view, base + 0x20, now);
                }),
                item(
                    "energy",
                    "Energy now",
                    0x20,
                    U16,
                    Kind::Limited(1, |view, base| U16.get(view, base + 0x22)),
                ),
                count("max-reserve", "Reserve tank capacity", 0x32, U16, 400).then(|view, base| {
                    let most = U16.get(view, base + 0x32);
                    let now = U16.get(view, base + 0x34).min(most);
                    U16.set(view, base + 0x34, now);
                    // The supply mode exists only with a tank (1 is automatic).
                    let mode = U16.get(view, base + 0x1E);
                    let mode = if most == 0 { 0 } else { mode.max(1) };
                    U16.set(view, base + 0x1E, mode);
                }),
                limited("reserve", "Reserve energy now", 0x34, |view, base| {
                    U16.get(view, base + 0x32)
                }),
            ],
        ),
        group(
            "Weapons",
            &[
                count("max-missiles", "Missile capacity", 0x26, U16, 230).then(|view, base| {
                    let now = U16.get(view, base + 0x24).min(U16.get(view, base + 0x26));
                    U16.set(view, base + 0x24, now);
                }),
                limited("missiles", "Missiles now", 0x24, |view, base| {
                    U16.get(view, base + 0x26)
                }),
                count("max-supers", "Super Missile capacity", 0x2A, U16, 50).then(|view, base| {
                    let now = U16.get(view, base + 0x28).min(U16.get(view, base + 0x2A));
                    U16.set(view, base + 0x28, now);
                }),
                limited("supers", "Super Missiles now", 0x28, |view, base| {
                    U16.get(view, base + 0x2A)
                }),
                count("max-bombs", "Power Bomb capacity", 0x2E, U16, 50).then(|view, base| {
                    let now = U16.get(view, base + 0x2C).min(U16.get(view, base + 0x2E));
                    U16.set(view, base + 0x2C, now);
                }),
                limited("bombs", "Power Bombs now", 0x2C, |view, base| {
                    U16.get(view, base + 0x2E)
                }),
            ],
        ),
        group(
            "Equipment (switch on in the game)",
            &[
                suit("charge", "Charge Beam", 7, 4),
                suit("ice", "Ice Beam", 6, 1),
                suit("wave", "Wave Beam", 6, 0),
                suit("spazer", "Spazer", 6, 2),
                suit("plasma", "Plasma Beam", 6, 3),
                suit("varia", "Varia Suit", 2, 0),
                suit("gravity", "Gravity Suit", 2, 5),
                suit("morph", "Morphing Ball", 2, 2),
                suit("bomb", "Bombs", 3, 4),
                suit("spring", "Spring Ball", 2, 1),
                suit("screw", "Screw Attack", 2, 3),
                flag("grapple", "Grappling Beam", 3, 6).then(metroid_tools),
                flag("xray", "X-Ray Scope", 3, 7).then(metroid_tools),
                suit("hijump", "Hi-Jump Boots", 3, 0),
                suit("space", "Space Jump", 3, 1),
                suit("speed", "Speed Booster", 3, 5),
            ],
        ),
    ],
    releases: &[
        tested(
            "japan-usa",
            "Japan and USA",
            Code::Snes(0xF8DF),
            "Super Metroid (Japan, USA) (En,Ja)",
        ),
        loaded(
            "europe",
            "Europe",
            Code::Snes(0x7BFB),
            "Super Metroid (Europe) (En,Fr,De)",
        ),
    ],
};

// --- Chrono Trigger -------------------------------------------------------

const CHRONO_FILE: usize = 0xA00;

fn chrono_slots(view: &[u8]) -> Vec<Slot> {
    (0..3)
        .filter(|file| view[0x1FF8 + 2 * file..0x1FFA + 2 * file] == [0x1B, 0xE4])
        .map(|file| Slot {
            key: format!("file{}", file + 1),
            name: format!("File {}", file + 1),
            base: file * CHRONO_FILE,
            range: file * CHRONO_FILE..(file + 1) * CHRONO_FILE,
        })
        .collect()
}

/// Added from the last word to the first; each carry goes into the next one.
fn chrono_sum(file: &[u8]) -> u16 {
    let words = file.chunks_exact(2).rev();
    words.fold(0u32, |sum, word| {
        (sum & 0xFFFF) + (sum >> 16) + u32::from(u16le(word, 0))
    }) as u16
}

fn chrono_sane(view: &[u8], slot: &Slot) -> bool {
    U24.get(view, slot.base + 0x5E0) <= 9_999_999
        && (0..7).all(|who| {
            let at = slot.base + 0x200 + who * 0x50;
            let hp = u16le(view, at + 0x3F);
            (1..=99).contains(&view[at + 0x12])
                && (1..=999).contains(&hp)
                && u16le(view, at + 3) <= hp
                && u16le(view, at + 7) <= u16le(view, at + 9)
                && u16le(view, at + 9) <= 99
        })
}

pub(super) static CHRONO_TRIGGER: Definition = Definition {
    partly: (&[], ""),
    unseen: &["*.silver"],
    info: FormatInfo {
        id: "snes-chrono-trigger",
        game: "Chrono Trigger",
        platform: "SNES",
        notes: "Gold and each character's health, magic and base values. Items, equipment, \
                levels and story progress are not changed.",
    },
    store: Store::Plain(0x2000),
    slots: Slots::Custom(chrono_slots),
    sums: Sums::Custom(|view, slot| {
        let sum = chrono_sum(&view[slot.range.clone()]);
        let file = slot.base / CHRONO_FILE;
        vec![Sum::new("checksum", 0x1FF0 + 2 * file, &sum.to_le_bytes())]
    }),
    copies: Copies::None,
    sane: chrono_sane,
    refuse: never_refused,
    // Two bytes are too little to name a damaged file by.
    marker_is_proof: false,
    groups: &[
        group(
            "Party",
            &[
                count("gold", "Gold", 0x5E0, U24, 9_999_999),
                count("silver", "Silver points", 0x655, U8, 200),
            ],
        ),
        Group {
            title: "",
            entries: &["Crono", "Marle", "Lucca", "Robo", "Frog", "Ayla", "Magus"],
            stride: 0x50,
            present: |_, _, _| true,
            items: &[
                item("level", "Level", 0x212, U8, Kind::Shown),
                item("max-hp", "Most HP", 0x23F, U16, Kind::Number(1, 999)).then(|view, base| {
                    // The value before equipment, which the game starts from.
                    let most = U16.get(view, base + 0x23F);
                    U16.set(view, base + 0x205, most);
                    let now = U16.get(view, base + 0x203).min(most);
                    U16.set(view, base + 0x203, now);
                }),
                item(
                    "hp",
                    "HP now",
                    0x203,
                    U16,
                    Kind::Limited(0, |view, base| U16.get(view, base + 0x23F)),
                ),
                count("max-mp", "Most MP", 0x209, U16, 99).then(|view, base| {
                    let now = U16.get(view, base + 0x207).min(U16.get(view, base + 0x209));
                    U16.set(view, base + 0x207, now);
                }),
                item(
                    "mp",
                    "MP now",
                    0x207,
                    U16,
                    Kind::Limited(0, |view, base| U16.get(view, base + 0x209)),
                ),
                count("power", "Base power", 0x20B, U8, 99),
                count("stamina", "Base stamina", 0x20C, U8, 99),
                count("speed", "Base speed", 0x20D, U8, 16),
                count("magic", "Base magic", 0x20E, U8, 99),
                count("hit", "Base hit", 0x20F, U8, 99),
                count("evade", "Base evade", 0x210, U8, 99),
                count("defence", "Base magic defence", 0x211, U8, 99),
            ],
        },
    ],
    releases: &[
        tested("usa", "USA", Code::Snes(0x788C), "Chrono Trigger (USA)"),
        loaded(
            "japan",
            "Japan",
            Code::Snes(0xB3BC),
            "Chrono Trigger (Japan)",
        ),
        untested(
            "japan-trial",
            "Japan (trial version)",
            Code::Snes(0xC101),
            "Chrono Trigger - Trial Version (Japan) (Demo)",
        ),
    ],
};

// --- Donkey Kong Country ---------------------------------------------------

const DKC_FILE: usize = 0x2A8;
const DKC_PLAYER: usize = 0x154;

/// Each file has room for two players; one that is used begins `ARER`.
fn dkc_slots(view: &[u8]) -> Vec<Slot> {
    (0..6)
        .map(|n| (n / 2, n % 2))
        .map(|(file, player)| (file, player, file * DKC_FILE + player * DKC_PLAYER))
        .filter(|(_, _, at)| &view[at + 0xC..at + 0x10] == b"ARER")
        .map(|(file, player, at)| {
            let second = if player == 1 { ", player 2" } else { "" };
            Slot {
                key: format!("file{}p{}", file + 1, player + 1),
                name: format!("File {}{second}", file + 1),
                base: at,
                range: at + 8..at + 0x11E,
            }
        })
        .collect()
}

/// The game's own count of what was done: one for every bit of a level.
fn dkc_rate_of(view: &[u8], base: usize) -> u64 {
    let levels = &view[base + 0x17..base + 0xF8];
    let bits = levels.iter().map(|byte| (byte & 0x7F).count_ones());
    u64::from(bits.sum::<u32>())
}

fn dkc_sane(view: &[u8], slot: &Slot) -> bool {
    view[slot.base + 0x10] <= 2 && u64::from(view[slot.base + 0x16]) == dkc_rate_of(view, slot.base)
}

fn dkc_rate(view: &mut [u8], base: usize) {
    let rate = dkc_rate_of(view, base);
    U8.set(view, base + 0x16, rate);
}

/// A level that is not cleared has no one who cleared it, and the game keeps
/// some of them a second time on the map (`MAP` bytes on).
fn dkc_cleared<const AT: usize, const MAP: usize>(view: &mut [u8], base: usize) {
    let level = base + AT;
    if view[level] & 1 == 0 {
        view[level] &= 0x7F;
    }
    if MAP != 0 {
        view[level + MAP] = view[level] & 0x81;
    }
    dkc_rate(view, base);
}

const DKC_UNSEEN: &[&str] = &[
    "file*.jungle-hijinxs",
    "file*.ropey-rampage",
    "file*.reptile-rumble",
    "file*.coral-capers",
    "file*.barrel-cannon-canyon",
    "file*.very-gnawtys-lair",
    "file*.winkys-walkway",
    "file*.mine-cart-carnage",
    "file*.bouncy-bonanza",
    "file*.stop-go-station",
    "file*.millstone-mayhem",
    "file*.neckys-nuts",
    "file*.vulture-culture",
    "file*.tree-top-town",
    "file*.forest-frenzy",
    "file*.temple-tempest",
    "file*.orang-utan-gang",
    "file*.clam-city",
    "file*.bumble-b-rumble",
    "file*.snow-barrel-blast",
    "file*.slipslide-ride",
    "file*.ice-age-alley",
    "file*.croctopus-chase",
    "file*.torchlight-trouble",
    "file*.rope-bridge-rumble",
    "file*.really-gnawty-rampage",
    "file*.oil-drum-alley",
    "file*.trick-track-trek",
    "file*.elevator-antics",
    "file*.poison-pond",
    "file*.mine-cart-madness",
    "file*.blackout-basement",
    "file*.boss-dumb-drum",
    "file*.tanked-up-trouble",
    "file*.manic-mincers",
    "file*.misty-mine",
    "file*.loppy-lights",
    "file*.platform-perils",
    "file*.neckys-revenge",
    "file*.gang-plank-galleon",
];

pub(super) static DONKEY_KONG_COUNTRY: Definition = Definition {
    partly: (&[], ""),
    // A bonus room found was seen in the game (USA and Europe), with its completion
    // count; clearing a level was not.
    unseen: DKC_UNSEEN,
    info: FormatInfo {
        id: "snes-donkey-kong-country",
        game: "Donkey Kong Country",
        platform: "SNES",
        notes: "Levels cleared and bonus rooms found, with the completion count. Lives and \
                collected items are not changed.",
    },
    store: Store::Plain(0x800),
    slots: Slots::Custom(dkc_slots),
    sums: Sums::Rule(&[SumRule {
        name: "checksum",
        at: SumAt::Slot(8),
        over: (0xC, 0x11E),
        gap: (0, 0),
        algorithm: Algorithm::AddXor32,
    }]),
    copies: Copies::None,
    sane: dkc_sane,
    refuse: never_refused,
    marker_is_proof: true,
    groups: &[
        group(
            "Kongo Jungle",
            &[
                flag("jungle-hijinxs", "Jungle Hijinxs: cleared", 0x2E, 0)
                    .then(dkc_cleared::<0x2E, 0>),
                flag("jungle-hijinxs-1", "Jungle Hijinxs: bonus room 1", 0x2E, 1).then(dkc_rate),
                flag("jungle-hijinxs-2", "Jungle Hijinxs: bonus room 2", 0x2E, 2).then(dkc_rate),
                flag("ropey-rampage", "Ropey Rampage: cleared", 0x24, 0)
                    .then(dkc_cleared::<0x24, 0>),
                flag("ropey-rampage-1", "Ropey Rampage: bonus room 1", 0x24, 1).then(dkc_rate),
                flag("ropey-rampage-2", "Ropey Rampage: bonus room 2", 0x24, 2).then(dkc_rate),
                flag("reptile-rumble", "Reptile Rumble: cleared", 0x19, 0)
                    .then(dkc_cleared::<0x19, 0>),
                flag("reptile-rumble-1", "Reptile Rumble: bonus room 1", 0x19, 1).then(dkc_rate),
                flag("reptile-rumble-2", "Reptile Rumble: bonus room 2", 0x19, 2).then(dkc_rate),
                flag("reptile-rumble-3", "Reptile Rumble: bonus room 3", 0x19, 3).then(dkc_rate),
                flag("coral-capers", "Coral Capers: cleared", 0xD7, 0).then(dkc_cleared::<0xD7, 0>),
                flag(
                    "barrel-cannon-canyon",
                    "Barrel Cannon Canyon: cleared",
                    0x2F,
                    0,
                )
                .then(dkc_cleared::<0x2F, 0>),
                flag(
                    "barrel-cannon-canyon-1",
                    "Barrel Cannon Canyon: bonus room 1",
                    0x2F,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "barrel-cannon-canyon-2",
                    "Barrel Cannon Canyon: bonus room 2",
                    0x2F,
                    2,
                )
                .then(dkc_rate),
                flag("very-gnawtys-lair", "Very Gnawty's Lair: cleared", 0xF8, 0)
                    .then(dkc_cleared::<0xF8, 0xC>),
            ],
        ),
        group(
            "Monkey Mines",
            &[
                flag("winkys-walkway", "Winky's Walkway: cleared", 0xF1, 0)
                    .then(dkc_cleared::<0xF1, 0>),
                flag("winkys-walkway-1", "Winky's Walkway: bonus room 1", 0xF1, 1).then(dkc_rate),
                flag("mine-cart-carnage", "Mine Cart Carnage: cleared", 0x46, 0)
                    .then(dkc_cleared::<0x46, 0>),
                flag("bouncy-bonanza", "Bouncy Bonanza: cleared", 0x1F, 0)
                    .then(dkc_cleared::<0x1F, 0>),
                flag("bouncy-bonanza-1", "Bouncy Bonanza: bonus room 1", 0x1F, 1).then(dkc_rate),
                flag("bouncy-bonanza-2", "Bouncy Bonanza: bonus room 2", 0x1F, 2).then(dkc_rate),
                flag("stop-go-station", "Stop & Go Station: cleared", 0x49, 0)
                    .then(dkc_cleared::<0x49, 0>),
                flag(
                    "stop-go-station-1",
                    "Stop & Go Station: bonus room 1",
                    0x49,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "stop-go-station-2",
                    "Stop & Go Station: bonus room 2",
                    0x49,
                    2,
                )
                .then(dkc_rate),
                flag("millstone-mayhem", "Millstone Mayhem: cleared", 0x5A, 0)
                    .then(dkc_cleared::<0x5A, 0>),
                flag(
                    "millstone-mayhem-1",
                    "Millstone Mayhem: bonus room 1",
                    0x5A,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "millstone-mayhem-2",
                    "Millstone Mayhem: bonus room 2",
                    0x5A,
                    2,
                )
                .then(dkc_rate),
                flag(
                    "millstone-mayhem-3",
                    "Millstone Mayhem: bonus room 3",
                    0x5A,
                    3,
                )
                .then(dkc_rate),
                flag("neckys-nuts", "Necky's Nuts: cleared", 0xF9, 0)
                    .then(dkc_cleared::<0xF9, 0xC>),
            ],
        ),
        group(
            "Vine Valley",
            &[
                flag("vulture-culture", "Vulture Culture: cleared", 0xBD, 0)
                    .then(dkc_cleared::<0xBD, 0>),
                flag(
                    "vulture-culture-1",
                    "Vulture Culture: bonus room 1",
                    0xBD,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "vulture-culture-2",
                    "Vulture Culture: bonus room 2",
                    0xBD,
                    2,
                )
                .then(dkc_rate),
                flag(
                    "vulture-culture-3",
                    "Vulture Culture: bonus room 3",
                    0xBD,
                    3,
                )
                .then(dkc_rate),
                flag("tree-top-town", "Tree Top Town: cleared", 0xBC, 0)
                    .then(dkc_cleared::<0xBC, 0>),
                flag("tree-top-town-1", "Tree Top Town: bonus room 1", 0xBC, 1).then(dkc_rate),
                flag("tree-top-town-2", "Tree Top Town: bonus room 2", 0xBC, 2).then(dkc_rate),
                flag("forest-frenzy", "Forest Frenzy: cleared", 0xE8, 0)
                    .then(dkc_cleared::<0xE8, 0>),
                flag("forest-frenzy-1", "Forest Frenzy: bonus room 1", 0xE8, 1).then(dkc_rate),
                flag("forest-frenzy-2", "Forest Frenzy: bonus room 2", 0xE8, 2).then(dkc_rate),
                flag("temple-tempest", "Temple Tempest: cleared", 0x5B, 0)
                    .then(dkc_cleared::<0x5B, 0>),
                flag("temple-tempest-1", "Temple Tempest: bonus room 1", 0x5B, 1).then(dkc_rate),
                flag("temple-tempest-2", "Temple Tempest: bonus room 2", 0x5B, 2).then(dkc_rate),
                flag("orang-utan-gang", "Orang-utan Gang: cleared", 0x25, 0)
                    .then(dkc_cleared::<0x25, 0>),
                flag(
                    "orang-utan-gang-1",
                    "Orang-utan Gang: bonus room 1",
                    0x25,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "orang-utan-gang-2",
                    "Orang-utan Gang: bonus room 2",
                    0x25,
                    2,
                )
                .then(dkc_rate),
                flag(
                    "orang-utan-gang-3",
                    "Orang-utan Gang: bonus room 3",
                    0x25,
                    3,
                )
                .then(dkc_rate),
                flag(
                    "orang-utan-gang-4",
                    "Orang-utan Gang: bonus room 4",
                    0x25,
                    4,
                )
                .then(dkc_rate),
                flag(
                    "orang-utan-gang-5",
                    "Orang-utan Gang: bonus room 5",
                    0x25,
                    5,
                )
                .then(dkc_rate),
                flag("clam-city", "Clam City: cleared", 0xF6, 0).then(dkc_cleared::<0xF6, 0>),
                flag("bumble-b-rumble", "Bumble B Rumble: cleared", 0xFD, 0)
                    .then(dkc_cleared::<0xFD, 0x4>),
            ],
        ),
        group(
            "Gorilla Glacier",
            &[
                flag("snow-barrel-blast", "Snow Barrel Blast: cleared", 0x3C, 0)
                    .then(dkc_cleared::<0x3C, 0>),
                flag(
                    "snow-barrel-blast-1",
                    "Snow Barrel Blast: bonus room 1",
                    0x3C,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "snow-barrel-blast-2",
                    "Snow Barrel Blast: bonus room 2",
                    0x3C,
                    2,
                )
                .then(dkc_rate),
                flag(
                    "snow-barrel-blast-3",
                    "Snow Barrel Blast: bonus room 3",
                    0x3C,
                    3,
                )
                .then(dkc_rate),
                flag("slipslide-ride", "Slipslide Ride: cleared", 0x85, 0)
                    .then(dkc_cleared::<0x85, 0>),
                flag("slipslide-ride-1", "Slipslide Ride: bonus room 1", 0x85, 1).then(dkc_rate),
                flag("slipslide-ride-2", "Slipslide Ride: bonus room 2", 0x85, 2).then(dkc_rate),
                flag("slipslide-ride-3", "Slipslide Ride: bonus room 3", 0x85, 3).then(dkc_rate),
                flag("ice-age-alley", "Ice Age Alley: cleared", 0xBF, 0)
                    .then(dkc_cleared::<0xBF, 0>),
                flag("ice-age-alley-1", "Ice Age Alley: bonus room 1", 0xBF, 1).then(dkc_rate),
                flag("ice-age-alley-2", "Ice Age Alley: bonus room 2", 0xBF, 2).then(dkc_rate),
                flag("croctopus-chase", "Croctopus Chase: cleared", 0x56, 0)
                    .then(dkc_cleared::<0x56, 0>),
                flag("torchlight-trouble", "Torchlight Trouble: cleared", 0x2C, 0)
                    .then(dkc_cleared::<0x2C, 0>),
                flag(
                    "torchlight-trouble-1",
                    "Torchlight Trouble: bonus room 1",
                    0x2C,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "torchlight-trouble-2",
                    "Torchlight Trouble: bonus room 2",
                    0x2C,
                    2,
                )
                .then(dkc_rate),
                flag("rope-bridge-rumble", "Rope Bridge Rumble: cleared", 0xE6, 0)
                    .then(dkc_cleared::<0xE6, 0>),
                flag(
                    "rope-bridge-rumble-1",
                    "Rope Bridge Rumble: bonus room 1",
                    0xE6,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "rope-bridge-rumble-2",
                    "Rope Bridge Rumble: bonus room 2",
                    0xE6,
                    2,
                )
                .then(dkc_rate),
                flag(
                    "really-gnawty-rampage",
                    "Really Gnawty Rampage: cleared",
                    0xFA,
                    0,
                )
                .then(dkc_cleared::<0xFA, 0x6>),
            ],
        ),
        group(
            "Kremkroc Industries Inc.",
            &[
                flag("oil-drum-alley", "Oil Drum Alley: cleared", 0x58, 0)
                    .then(dkc_cleared::<0x58, 0>),
                flag("oil-drum-alley-1", "Oil Drum Alley: bonus room 1", 0x58, 1).then(dkc_rate),
                flag("oil-drum-alley-2", "Oil Drum Alley: bonus room 2", 0x58, 2).then(dkc_rate),
                flag("oil-drum-alley-3", "Oil Drum Alley: bonus room 3", 0x58, 3).then(dkc_rate),
                flag("oil-drum-alley-4", "Oil Drum Alley: bonus room 4", 0x58, 4).then(dkc_rate),
                flag("trick-track-trek", "Trick Track Trek: cleared", 0x47, 0)
                    .then(dkc_cleared::<0x47, 0>),
                flag(
                    "trick-track-trek-1",
                    "Trick Track Trek: bonus room 1",
                    0x47,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "trick-track-trek-2",
                    "Trick Track Trek: bonus room 2",
                    0x47,
                    2,
                )
                .then(dkc_rate),
                flag(
                    "trick-track-trek-3",
                    "Trick Track Trek: bonus room 3",
                    0x47,
                    3,
                )
                .then(dkc_rate),
                flag("elevator-antics", "Elevator Antics: cleared", 0x30, 0)
                    .then(dkc_cleared::<0x30, 0>),
                flag(
                    "elevator-antics-1",
                    "Elevator Antics: bonus room 1",
                    0x30,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "elevator-antics-2",
                    "Elevator Antics: bonus room 2",
                    0x30,
                    2,
                )
                .then(dkc_rate),
                flag(
                    "elevator-antics-3",
                    "Elevator Antics: bonus room 3",
                    0x30,
                    3,
                )
                .then(dkc_rate),
                flag("poison-pond", "Poison Pond: cleared", 0x3A, 0).then(dkc_cleared::<0x3A, 0>),
                flag("mine-cart-madness", "Mine Cart Madness: cleared", 0x3F, 0)
                    .then(dkc_cleared::<0x3F, 0>),
                flag(
                    "mine-cart-madness-1",
                    "Mine Cart Madness: bonus room 1",
                    0x3F,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "mine-cart-madness-2",
                    "Mine Cart Madness: bonus room 2",
                    0x3F,
                    2,
                )
                .then(dkc_rate),
                flag(
                    "mine-cart-madness-3",
                    "Mine Cart Madness: bonus room 3",
                    0x3F,
                    3,
                )
                .then(dkc_rate),
                flag("blackout-basement", "Blackout Basement: cleared", 0x59, 0)
                    .then(dkc_cleared::<0x59, 0>),
                flag(
                    "blackout-basement-1",
                    "Blackout Basement: bonus room 1",
                    0x59,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "blackout-basement-2",
                    "Blackout Basement: bonus room 2",
                    0x59,
                    2,
                )
                .then(dkc_rate),
                flag("boss-dumb-drum", "Boss Dumb Drum: cleared", 0xFB, 0)
                    .then(dkc_cleared::<0xFB, 0x4>),
            ],
        ),
        group(
            "Chimp Caverns",
            &[
                flag("tanked-up-trouble", "Tanked Up Trouble: cleared", 0x48, 0)
                    .then(dkc_cleared::<0x48, 0>),
                flag(
                    "tanked-up-trouble-1",
                    "Tanked Up Trouble: bonus room 1",
                    0x48,
                    1,
                )
                .then(dkc_rate),
                flag("manic-mincers", "Manic Mincers: cleared", 0x2A, 0)
                    .then(dkc_cleared::<0x2A, 0>),
                flag("manic-mincers-1", "Manic Mincers: bonus room 1", 0x2A, 1).then(dkc_rate),
                flag("manic-mincers-2", "Manic Mincers: bonus room 2", 0x2A, 2).then(dkc_rate),
                flag("misty-mine", "Misty Mine: cleared", 0x22, 0).then(dkc_cleared::<0x22, 0>),
                flag("misty-mine-1", "Misty Mine: bonus room 1", 0x22, 1).then(dkc_rate),
                flag("misty-mine-2", "Misty Mine: bonus room 2", 0x22, 2).then(dkc_rate),
                flag("loppy-lights", "Loppy Lights: cleared", 0x4E, 0).then(dkc_cleared::<0x4E, 0>),
                flag("loppy-lights-1", "Loppy Lights: bonus room 1", 0x4E, 1).then(dkc_rate),
                flag("loppy-lights-2", "Loppy Lights: bonus room 2", 0x4E, 2).then(dkc_rate),
                flag("platform-perils", "Platform Perils: cleared", 0x43, 0)
                    .then(dkc_cleared::<0x43, 0>),
                flag(
                    "platform-perils-1",
                    "Platform Perils: bonus room 1",
                    0x43,
                    1,
                )
                .then(dkc_rate),
                flag(
                    "platform-perils-2",
                    "Platform Perils: bonus room 2",
                    0x43,
                    2,
                )
                .then(dkc_rate),
                flag("neckys-revenge", "Necky's Revenge: cleared", 0xFC, 0)
                    .then(dkc_cleared::<0xFC, 0x2>),
            ],
        ),
        group(
            "Gang-Plank Galleon",
            &[
                flag("gang-plank-galleon", "Gang-Plank Galleon: cleared", 0x76, 0)
                    .then(dkc_cleared::<0x76, 0xA>),
            ],
        ),
    ],
    // Europe was tried in the game too; the later revisions' own saves pass
    // every check here.
    releases: &[
        tested(
            "usa",
            "USA",
            Code::Snes(0xEF80),
            "Donkey Kong Country (USA)",
        ),
        tested(
            "europe",
            "Europe",
            Code::Snes(0xA109),
            "Donkey Kong Country (Europe) (En,Fr,De)",
        ),
        same_layout(
            "usa-later",
            "USA (Rev 1 and 2)",
            Code::Snes(0xD17C),
            "Donkey Kong Country (USA) (Rev 1)",
        )
        .also(&[(Code::Snes(0x2BCC), "Donkey Kong Country (USA) (Rev 2)")]),
        same_layout(
            "europe-rev1",
            "Europe (Rev 1)",
            Code::Snes(0x53B7),
            "Donkey Kong Country (Europe) (En,Fr,De) (Rev 1)",
        ),
        untested(
            "japan",
            "Japan (Super Donkey Kong)",
            Code::Snes(0x0C17),
            "Super Donkey Kong (Japan)",
        ),
    ],
};

// --- Final Fantasy VI ------------------------------------------------------

const FF6_CHARACTER: usize = 0x25;
/// Fourteen party members; the two records after them are for guests.
const FF6_PARTY: usize = 14;

fn ff6_there(view: &[u8], base: usize, who: usize) -> bool {
    let at = base + who * FF6_CHARACTER;
    view[at] != 0xFF && (1..=99).contains(&view[at + 8])
}

fn ff6_party(view: &[u8], base: usize) -> usize {
    (0..FF6_PARTY)
        .filter(|who| ff6_there(view, base, *who))
        .count()
}

/// The top two bits of a capacity are an equipment bonus.
const FF6_CAPACITY: Num = Num {
    bytes: 2,
    big: false,
    shift: 0,
    bits: 14,
    bcd: false,
};

fn ff6_sane(view: &[u8], slot: &Slot) -> bool {
    ff6_party(view, slot.base) > 0
        && U24.get(view, slot.base + 0x260) <= 9_999_999
        && U24.get(view, slot.base + 0x266) <= 9_999_999
        && view[slot.base + 0x264] < 60
        && view[slot.base + 0x265] < 60
        && (0..FF6_PARTY).all(|who| {
            let at = slot.base + who * FF6_CHARACTER;
            let cap = |offset| FF6_CAPACITY.get(view, at + offset);
            !ff6_there(view, slot.base, who)
                || (view[at] < 64
                    && cap(0xB) <= 9999
                    && cap(0xF) <= 999
                    && U16.get(view, at + 9) <= cap(0xB)
                    && (!ff6_wounded(view, at) || U16.get(view, at + 9) == 0)
                    && U16.get(view, at + 0xD) <= cap(0xF))
        })
}

/// Wounded (knocked out) is the top bit of the first status byte.
fn ff6_wounded(view: &[u8], base: usize) -> bool {
    view[base + 0x14] & 0x80 != 0
}

fn ff6_hp_limit(view: &[u8], base: usize) -> u64 {
    if ff6_wounded(view, base) {
        0
    } else {
        FF6_CAPACITY.get(view, base + 0xB)
    }
}

fn ff6_within<const NOW: usize>(view: &mut [u8], base: usize) {
    let most = FF6_CAPACITY.get(view, base + NOW + 2);
    let now = U16.get(view, base + NOW).min(most);
    U16.set(view, base + NOW, now);
}

/// The slots, checksums and values the SNES game and the Game Boy Advance
/// version share.
const FF6_GROUPS: &[Group] = &[
    group("Party", &[count("gil", "Gil", 0x260, U24, 9_999_999)]),
    Group {
        title: "",
        entries: &[
            "Member 1",
            "Member 2",
            "Member 3",
            "Member 4",
            "Member 5",
            "Member 6",
            "Member 7",
            "Member 8",
            "Member 9",
            "Member 10",
            "Member 11",
            "Member 12",
            "Member 13",
            "Member 14",
        ],
        stride: FF6_CHARACTER,
        present: |view, slot, who| ff6_there(view, slot.base, who),
        items: &[
            item(
                "max-hp",
                "HP capacity",
                0xB,
                FF6_CAPACITY,
                Kind::Number(1, 9999),
            )
            .then(ff6_within::<9>),
            // A wounded member has no HP until healed in the game.
            item("hp", "HP now", 9, U16, Kind::Limited(1, ff6_hp_limit)),
            item(
                "max-mp",
                "MP capacity",
                0xF,
                FF6_CAPACITY,
                Kind::Number(0, 999),
            )
            .then(ff6_within::<0xD>),
            item(
                "mp",
                "MP now",
                0xD,
                U16,
                Kind::Limited(0, |view, base| FF6_CAPACITY.get(view, base + 0xF)),
            ),
        ],
    },
];

const FF6_SUMS: Sums = Sums::Rule(&[SumRule {
    name: "checksum",
    at: SumAt::Slot(0x9FE),
    over: (0, 0x9FE),
    gap: (0, 0),
    algorithm: Algorithm::Bytes16 { start: 0 },
}]);

pub(super) static FINAL_FANTASY_VI: Definition = Definition {
    partly: (&[], ""),
    // Gil and HP capacity were seen in the game (USA) after an edit.
    unseen: &["file*.*.hp", "file*.*.mp", "file*.*.max-mp"],
    info: FormatInfo {
        id: "snes-final-fantasy-vi",
        game: "Final Fantasy VI",
        platform: "SNES",
        notes: "Money, and the HP and MP of the party. Levels, equipment, items, magic and the \
                story are not changed. The save does not name the game, so choose the release or \
                the ROM carefully.",
    },
    store: Store::Plain(0x2000),
    // The file has no name in it: a slot was used when its checksum is not
    // zero, and the release says which game it is.
    slots: Slots::Rule(SlotRule::files(3, 0xA00, (0, 0xA00)).used(0x9FE, U16)),
    sums: FF6_SUMS,
    copies: Copies::None,
    sane: ff6_sane,
    refuse: never_refused,
    marker_is_proof: false,
    groups: FF6_GROUPS,
    // Never sold in Europe on the SNES.
    releases: &[
        tested(
            "usa",
            "USA (Final Fantasy III)",
            Code::Snes(0x5F32),
            "Final Fantasy III (USA)",
        ),
        same_layout(
            "usa-rev1",
            "USA (Final Fantasy III, Rev 1)",
            Code::Snes(0x8A60),
            "Final Fantasy III (USA) (Rev 1)",
        ),
        untested(
            "japan",
            "Japan",
            Code::Snes(0xA172),
            "Final Fantasy VI (Japan)",
        ),
    ],
};

/// Final Fantasy VI Advance keeps the SNES game's three slots at the start
/// of its save, and its own records (espers, bestiary) after them, which
/// are not changed.
pub(super) static FINAL_FANTASY_VI_ADVANCE: Definition = Definition {
    partly: (&[], ""),
    // Gil and HP capacity were seen in the game (Europe) after an edit; the
    // USA release's own saves pass every check here.
    unseen: &["file*.*.hp", "file*.*.mp", "file*.*.max-mp"],
    info: FormatInfo {
        id: "gba-final-fantasy-vi-advance",
        game: "Final Fantasy VI Advance",
        platform: "Game Boy Advance",
        notes: "Money, and the HP and MP of the party, as in the SNES game. Levels, equipment, \
                items, magic, espers and the story are not changed.",
    },
    store: Store::Plain(0x8000),
    slots: Slots::Rule(
        SlotRule::files(3, 0xA00, (0, 0xA00))
            .file_marker(0x1F00, b"FINAL FANTASY VI     ADVANCE    ")
            .used(0x9FE, U16),
    ),
    sums: FF6_SUMS,
    copies: Copies::None,
    sane: ff6_sane,
    refuse: never_refused,
    marker_is_proof: false,
    groups: FF6_GROUPS,
    releases: &[
        tested(
            "europe",
            "Europe",
            Code::Cart("BZ6P", 0),
            "Final Fantasy VI Advance (Europe) (En,Fr,De,Es,It)",
        ),
        same_layout(
            "usa",
            "USA",
            Code::Cart("BZ6E", 0),
            "Final Fantasy VI Advance (USA)",
        ),
        untested(
            "japan",
            "Japan",
            Code::Cart("BZ6J", 0),
            "Final Fantasy VI Advance (Japan)",
        ),
    ],
};
