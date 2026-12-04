//! Checksums a user template describes, and finding them in a person's own
//! save copies.
//!
//! A checksum is data like the rest of a template: where it is kept, which
//! bytes it covers (with an optional gap counted as zero), one algorithm from
//! a fixed catalogue, the byte order it is stored in, and an optional final
//! complement. Nothing here runs code from a template.
//!
//! A template's checksums are trusted for a save only while they match it:
//! an edit recomputes them only when every one was right in the save as
//! opened, and a save they do not match cannot be edited with the template
//! (the description, not the save, is then probably wrong).

use super::{ByteOrder, TemplateError, refuse};
use crate::identity_source::hashing::Crc32;
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Checksums one template may describe.
pub const MAX_CHECKSUMS: usize = 16;
/// The largest save [`find`] searches.
pub const MAX_FIND_BYTES: usize = 512 * 1024;
/// Candidates [`find`] returns at most.
pub const MAX_FOUND: usize = 50;

/// One checksum the game keeps in its save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateChecksum {
    pub name: String,
    /// Where the checksum is kept, in bytes from the start of the file.
    pub at: u64,
    /// The bytes it covers: `start` up to, not including, `end`.
    pub start: u64,
    pub end: u64,
    /// Bytes inside the covered range counted as zero (usually the checksum
    /// itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<Span>,
    pub algorithm: Algorithm,
    /// The order its bytes (and the words it adds up) are kept in.
    #[serde(default)]
    pub order: ByteOrder,
    #[serde(default, skip_serializing_if = "Finish::is_none")]
    pub finish: Finish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub start: u64,
    pub end: u64,
}

/// The checksum algorithms games commonly use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Algorithm {
    /// 8-bit sum of the bytes.
    Sum8,
    /// 16-bit sum of the bytes, starting from `start`.
    Sum16 {
        #[serde(default)]
        start: u16,
    },
    /// 16-bit sum of 16-bit words.
    Words16,
    /// 32-bit sum of 32-bit words, starting from `start`.
    Words32 {
        #[serde(default)]
        start: u32,
    },
    /// The 16-bit sum of 16-bit words in the upper half, their exclusive-or
    /// in the lower.
    AddXor32,
    /// CRC-16/CCITT-FALSE (polynomial 0x1021, starting from 0xFFFF).
    Crc16Ccitt,
    /// CRC-16/XMODEM (polynomial 0x1021, starting from 0).
    Crc16Xmodem,
    /// The usual CRC-32 (zlib, PNG, ZIP).
    Crc32,
}

/// What is done to the result before it is stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Finish {
    #[default]
    None,
    /// Every bit flipped.
    Invert,
    /// Subtracted from zero, so the bytes and the checksum add up to zero.
    Negate,
}

impl Finish {
    fn is_none(&self) -> bool {
        *self == Finish::None
    }
}

impl Algorithm {
    pub const ALL: [Algorithm; 8] = [
        Algorithm::Sum8,
        Algorithm::Sum16 { start: 0 },
        Algorithm::Words16,
        Algorithm::Words32 { start: 0 },
        Algorithm::AddXor32,
        Algorithm::Crc16Ccitt,
        Algorithm::Crc16Xmodem,
        Algorithm::Crc32,
    ];

    /// Bytes the stored checksum takes.
    pub fn width(self) -> usize {
        match self {
            Self::Sum8 => 1,
            Self::Sum16 { .. } | Self::Words16 | Self::Crc16Ccitt | Self::Crc16Xmodem => 2,
            Self::Words32 { .. } | Self::AddXor32 | Self::Crc32 => 4,
        }
    }

    /// Bytes per word it adds up (1 for byte sums and CRCs).
    fn word(self) -> usize {
        match self {
            Self::Words16 | Self::AddXor32 => 2,
            Self::Words32 { .. } => 4,
            _ => 1,
        }
    }

    fn mask(self) -> u64 {
        (1u64 << (8 * self.width())) - 1
    }

    /// The checksum of `bytes`, before any finish.
    pub fn of(self, bytes: &[u8], order: ByteOrder) -> u64 {
        let word = |chunk: &[u8]| -> u64 {
            let fold = |sum: u64, byte: &u8| sum << 8 | u64::from(*byte);
            match order {
                ByteOrder::Big => chunk.iter().fold(0, fold),
                ByteOrder::Little => chunk.iter().rev().fold(0, fold),
            }
        };
        match self {
            Self::Sum8 => bytes.iter().fold(0u64, |s, b| s + u64::from(*b)) & 0xFF,
            Self::Sum16 { start } => {
                bytes
                    .iter()
                    .fold(u64::from(start), |s, b| s + u64::from(*b))
                    & 0xFFFF
            }
            Self::Words16 => bytes.chunks_exact(2).map(word).sum::<u64>() & 0xFFFF,
            Self::Words32 { start } => {
                bytes
                    .chunks_exact(4)
                    .map(word)
                    .fold(u64::from(start), u64::wrapping_add)
                    & 0xFFFF_FFFF
            }
            Self::AddXor32 => {
                let (sum, mix) = bytes
                    .chunks_exact(2)
                    .map(word)
                    .fold((0u64, 0u64), |(s, x), w| (s + w, x ^ w));
                (sum & 0xFFFF) << 16 | mix
            }
            Self::Crc16Ccitt => u64::from(crc16(0xFFFF, bytes)),
            Self::Crc16Xmodem => u64::from(crc16(0, bytes)),
            Self::Crc32 => {
                let mut crc = Crc32::new();
                crc.update(bytes);
                u64::from(crc.finish())
            }
        }
    }

    fn describe(self) -> String {
        match self {
            Self::Sum8 => "8-bit sum of the bytes".into(),
            Self::Sum16 { start: 0 } => "16-bit sum of the bytes".into(),
            Self::Sum16 { start } => format!("16-bit sum of the bytes, starting from {start}"),
            Self::Words16 => "16-bit sum of 2-byte words".into(),
            Self::Words32 { start: 0 } => "32-bit sum of 4-byte words".into(),
            Self::Words32 { start } => {
                format!("32-bit sum of 4-byte words, starting from {start}")
            }
            Self::AddXor32 => "sum and exclusive-or of 2-byte words".into(),
            Self::Crc16Ccitt => "CRC-16 (CCITT)".into(),
            Self::Crc16Xmodem => "CRC-16 (XMODEM)".into(),
            Self::Crc32 => "CRC-32".into(),
        }
    }
}

/// CRC-16 with polynomial 0x1021, most significant bit first, no final
/// exclusive-or: CCITT-FALSE from 0xFFFF, XMODEM from 0.
pub fn crc16(start: u16, bytes: &[u8]) -> u16 {
    bytes.iter().fold(start, |mut crc, byte| {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                crc << 1 ^ 0x1021
            } else {
                crc << 1
            };
        }
        crc
    })
}

impl Finish {
    fn apply(self, value: u64, mask: u64) -> u64 {
        match self {
            Self::None => value,
            Self::Invert => !value & mask,
            Self::Negate => value.wrapping_neg() & mask,
        }
    }
}

impl TemplateChecksum {
    pub fn width(&self) -> usize {
        self.algorithm.width()
    }

    /// Where the stored checksum is.
    pub fn place(&self) -> Range<usize> {
        let at = self.at as usize;
        at..at + self.width()
    }

    fn covered(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }

    /// The value the game expects, from `save` as it is.
    pub fn expected(&self, save: &[u8]) -> u64 {
        let covered = self.covered();
        let mut bytes = save[covered.clone()].to_vec();
        if let Some(gap) = self.gap {
            let from = (gap.start as usize).max(covered.start);
            let to = (gap.end as usize).min(covered.end);
            if from < to {
                bytes[from - covered.start..to - covered.start].fill(0);
            }
        }
        let value = self.algorithm.of(&bytes, self.order);
        self.finish.apply(value, self.algorithm.mask())
    }

    /// The value stored in `save`.
    pub fn stored(&self, save: &[u8]) -> u64 {
        let bytes = &save[self.place()];
        let fold = |sum: u64, byte: &u8| sum << 8 | u64::from(*byte);
        match self.order {
            ByteOrder::Big => bytes.iter().fold(0, fold),
            ByteOrder::Little => bytes.iter().rev().fold(0, fold),
        }
    }

    pub fn ok(&self, save: &[u8]) -> bool {
        self.stored(save) == self.expected(save)
    }

    /// Stores the expected value in `save`.
    pub fn put(&self, save: &mut [u8]) {
        let value = self.expected(save);
        let width = self.width();
        for index in 0..width {
            let byte = (value >> (8 * index)) as u8;
            let place = match self.order {
                ByteOrder::Little => index,
                ByteOrder::Big => width - 1 - index,
            };
            save[self.at as usize + place] = byte;
        }
    }

    /// In words, without hexadecimal.
    pub fn describe(&self) -> String {
        let order = match (self.width(), self.order) {
            (1, _) => "",
            (_, ByteOrder::Little) => ", stored lowest byte first",
            (_, ByteOrder::Big) => ", stored highest byte first",
        };
        let finish = match self.finish {
            Finish::None => "",
            Finish::Invert => ", inverted",
            Finish::Negate => ", subtracted from zero",
        };
        let gap = match self.gap {
            Some(gap) if gap.start <= self.at && self.at < gap.end => {
                " (counting itself as zero)".to_string()
            }
            Some(gap) => format!(" (counting bytes {} to {} as zero)", gap.start, gap.end - 1),
            None => String::new(),
        };
        format!(
            "Position {}: {}, covering bytes {} to {}{gap}{order}{finish}",
            self.at,
            self.algorithm.describe(),
            self.start,
            self.end.saturating_sub(1),
        )
    }

    /// Whether it fits a save of `size` bytes on its own.
    pub fn check(&self, size: u64) -> Result<(), TemplateError> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > super::MAX_TEXT_CHARS {
            return refuse("a checksum needs a short name");
        }
        let width = self.width() as u64;
        if self.at.saturating_add(width) > size {
            return refuse(format!(
                "checksum “{name}” at position {} lies past the end of the save",
                self.at
            ));
        }
        if self.start >= self.end || self.end > size {
            return refuse(format!(
                "checksum “{name}” covers bytes outside the save, or none"
            ));
        }
        let word = self.algorithm.word() as u64;
        if (self.end - self.start) % word != 0 {
            return refuse(format!(
                "checksum “{name}” adds up {word}-byte words, so it must cover a whole number \
                 of them"
            ));
        }
        if let Some(gap) = self.gap
            && (gap.start >= gap.end || gap.end > size)
        {
            return refuse(format!("checksum “{name}” has an empty or outside gap"));
        }
        // Covering its own bytes is only possible when they count as zero.
        let place = self.at..self.at + width;
        let covers_itself = place.start < self.end && self.start < place.end;
        let gapped = self
            .gap
            .is_some_and(|gap| gap.start <= place.start && place.end <= gap.end);
        if covers_itself && !gapped {
            return refuse(format!(
                "checksum “{name}” covers its own bytes: count them as zero with a gap"
            ));
        }
        Ok(())
    }
}

/// A checksum [`find`] found, and how sure it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundChecksum {
    pub checksum: TemplateChecksum,
    /// Matches every copy, but by its size could match by chance: add a copy.
    pub weak: bool,
}

/// One copy's running totals for one algorithm and byte order, so the value
/// over any word-aligned range is found without adding it up again.
struct Totals {
    /// Sums of the words before each word boundary (bytes for byte sums).
    sum: Vec<u64>,
    /// Exclusive-or of the words before each boundary (sum and xor only).
    mix: Vec<u64>,
    /// CRC of the bytes before each position (CRCs only).
    crc: Vec<u64>,
}

impl Totals {
    fn new(copy: &[u8], algorithm: Algorithm, order: ByteOrder) -> Self {
        let mut totals = Totals {
            sum: vec![0],
            mix: vec![0],
            crc: Vec::new(),
        };
        match algorithm {
            Algorithm::Crc16Ccitt | Algorithm::Crc16Xmodem => {
                let mut crc = if algorithm == Algorithm::Crc16Ccitt {
                    0xFFFF
                } else {
                    0
                };
                totals.crc.push(u64::from(crc));
                for byte in copy {
                    crc = crc16(crc, std::slice::from_ref(byte));
                    totals.crc.push(u64::from(crc));
                }
            }
            Algorithm::Crc32 => {
                let mut crc = Crc32::new();
                totals.crc.push(u64::from(crc.clone().finish()));
                for byte in copy {
                    crc.update(std::slice::from_ref(byte));
                    totals.crc.push(u64::from(crc.clone().finish()));
                }
            }
            _ => {
                let word = algorithm.word();
                for chunk in copy.chunks_exact(word) {
                    let value = Algorithm::Words32 { start: 0 }.of_word(chunk, order);
                    totals
                        .sum
                        .push(totals.sum.last().unwrap().wrapping_add(value));
                    totals.mix.push(totals.mix.last().unwrap() ^ value);
                }
            }
        }
        totals
    }

    /// The checksum of `range` before any finish, with `zero` counted as
    /// zero (word-aligned; sums only), or `None` where it is not cheap.
    fn value(
        &self,
        algorithm: Algorithm,
        range: Range<usize>,
        zero: Option<Range<usize>>,
    ) -> Option<u64> {
        let word = algorithm.word();
        let sum = |r: &Range<usize>| self.sum[r.end / word].wrapping_sub(self.sum[r.start / word]);
        let mix = |r: &Range<usize>| self.mix[r.end / word] ^ self.mix[r.start / word];
        let mask = algorithm.mask();
        match algorithm {
            Algorithm::Crc16Ccitt | Algorithm::Crc16Xmodem | Algorithm::Crc32 => {
                (range.start == 0 && zero.is_none()).then(|| self.crc[range.end])
            }
            Algorithm::AddXor32 => {
                let (mut s, mut x) = (sum(&range), mix(&range));
                if let Some(z) = &zero {
                    s = s.wrapping_sub(sum(z));
                    x ^= mix(z);
                }
                Some((s & 0xFFFF) << 16 | x)
            }
            _ => {
                let mut s = sum(&range);
                if let Some(z) = &zero {
                    s = s.wrapping_sub(sum(z));
                }
                let start = match algorithm {
                    Algorithm::Sum16 { start } => u64::from(start),
                    Algorithm::Words32 { start } => u64::from(start),
                    _ => 0,
                };
                Some(s.wrapping_add(start) & mask)
            }
        }
    }
}

impl Algorithm {
    /// One word's value in the given order (any width up to 8 bytes).
    fn of_word(self, chunk: &[u8], order: ByteOrder) -> u64 {
        let fold = |sum: u64, byte: &u8| sum << 8 | u64::from(*byte);
        match order {
            ByteOrder::Big => chunk.iter().fold(0, fold),
            ByteOrder::Little => chunk.iter().rev().fold(0, fold),
        }
    }
}

/// Looks for a checksum in copies of one save (all the same size): a place
/// whose stored value is the checksum of the rest of the save (counted with
/// itself as zero), of everything before it, or of everything after it, in
/// every copy, and whose stored value is not the same in all of them.
pub fn find(copies: &[&[u8]]) -> Result<Vec<FoundChecksum>, String> {
    let Some(first) = copies.first() else {
        return Err("add copies of the save first".into());
    };
    let size = first.len();
    if copies.len() < 2 {
        return Err("add at least two copies of the save, made at different moments".into());
    }
    if copies.iter().any(|copy| copy.len() != size) {
        return Err("all copies must be the same size".into());
    }
    if size == 0 || size > MAX_FIND_BYTES {
        return Err(format!(
            "searching for checksums works on saves up to {} KiB",
            MAX_FIND_BYTES / 1024
        ));
    }
    // Places whose bytes differ between copies: a stored checksum changes
    // when the save does, and a blank area would "match" any blank sum.
    let changes = |place: Range<usize>| {
        copies
            .iter()
            .any(|copy| copy[place.clone()] != first[place.clone()])
    };
    let mut found = Vec::new();
    for algorithm in Algorithm::ALL {
        let width = algorithm.width();
        let word = algorithm.word();
        if width > size {
            continue;
        }
        let crc = matches!(
            algorithm,
            Algorithm::Crc16Ccitt | Algorithm::Crc16Xmodem | Algorithm::Crc32
        );
        for order in [ByteOrder::Little, ByteOrder::Big] {
            if width == 1 && order == ByteOrder::Big {
                continue;
            }
            let totals: Vec<Totals> = copies
                .iter()
                .map(|copy| Totals::new(copy, algorithm, order))
                .collect();
            for at in (0..=size - width).step_by(word) {
                let place = at..at + width;
                if !changes(place.clone()) {
                    continue;
                }
                let after = at + width;
                // (covered, counted as zero)
                let mut layouts: Vec<(Range<usize>, Option<Range<usize>>)> = Vec::new();
                if !crc && size % word == 0 {
                    layouts.push((0..size, Some(place.clone())));
                }
                if at > 0 {
                    layouts.push((0..at, None));
                }
                if after < size && (size - after) % word == 0 && (!crc || at < 256) {
                    layouts.push((after..size, None));
                }
                for (covered, zero) in layouts {
                    for finish in [Finish::None, Finish::Invert, Finish::Negate] {
                        let checksum = TemplateChecksum {
                            name: "Checksum".into(),
                            at: at as u64,
                            start: covered.start as u64,
                            end: covered.end as u64,
                            gap: zero.as_ref().map(|z| Span {
                                start: z.start as u64,
                                end: z.end as u64,
                            }),
                            algorithm,
                            order,
                            finish,
                        };
                        let agrees = copies.iter().zip(&totals).all(|(copy, totals)| {
                            let value = match totals.value(algorithm, covered.clone(), zero.clone())
                            {
                                Some(value) => value,
                                // Not cheap (a CRC of what follows): exact.
                                None => algorithm.of(&copy[covered.clone()], order),
                            };
                            finish.apply(value, algorithm.mask()) == checksum.stored(copy)
                        });
                        // Confirmed the slow, exact way before it is offered.
                        if agrees
                            && checksum.check(size as u64).is_ok()
                            && copies.iter().all(|copy| checksum.ok(copy))
                        {
                            found.push(FoundChecksum {
                                weak: width == 1 && copies.len() < 3,
                                checksum,
                            });
                            if found.len() >= 4 * MAX_FOUND {
                                return Ok(rank(found));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(rank(found))
}

/// Widest (least likely by chance) first, then by position.
fn rank(mut found: Vec<FoundChecksum>) -> Vec<FoundChecksum> {
    found.sort_by_key(|f| {
        (
            f.weak,
            std::cmp::Reverse(f.checksum.width()),
            f.checksum.at,
            f.checksum.start,
        )
    });
    found.truncate(MAX_FOUND);
    found
}
