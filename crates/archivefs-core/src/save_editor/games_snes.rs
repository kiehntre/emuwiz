//! Super Nintendo games. Each marker, checksum and second copy was checked
//! against saves the games themselves wrote.
//!
//! Field tables ported from game-tools-collection (see
//! `docs/THIRD_PARTY_NOTICES.md`).

use super::definition::*;
use super::release::{Code, loaded, tested, untested};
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
    slots: metroid_slots,
    sums: |view, slot| {
        let file = (slot.base - 0x10) / METROID_FILE;
        metroid_sum_places(view, file, slot.base)
    },
    copies: no_copies,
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
    slots: chrono_slots,
    sums: |view, slot| {
        let sum = chrono_sum(&view[slot.range.clone()]);
        let file = slot.base / CHRONO_FILE;
        vec![Sum::new("checksum", 0x1FF0 + 2 * file, &sum.to_le_bytes())]
    },
    copies: no_copies,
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
