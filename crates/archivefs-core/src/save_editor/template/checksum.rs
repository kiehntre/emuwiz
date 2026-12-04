//! Checksums a user template describes, and finding them in a person's own
//! save copies.
//!
//! A checksum is data like the rest of a template: where it is kept, which
//! bytes it covers (with an optional gap counted as zero), one algorithm from
//! a fixed catalogue, the byte order it is stored in, and what is done to the
//! result. It may be repeated for several save slots a fixed distance apart,
//! and a slot may count only while it holds a marker (so an empty or deleted
//! slot is left alone). Nothing here runs code from a template.
//!
//! The CRCs come from the `crc` crate's catalogue (CRC-16) and EmuWiz's own
//! verified CRC-32; the sums are a few lines each. Finding where a checksum
//! starts and ends uses running totals, as the MIT-licensed `delsum` tool's
//! range search does: the sum of any range is the difference of two totals,
//! so every start or end can be tried at once.
//!
//! A template's checksums are trusted for a save only while they match it:
//! an edit recomputes them only when every one in use was right in the save
//! as opened, and a save they do not match cannot be edited with the template
//! (the description, not the save, is then probably wrong).

use super::{ByteOrder, Marker, TemplateError, marker_bytes, refuse};
use crate::identity_source::hashing::Crc32;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::Range;

/// Checksums one template may describe.
pub const MAX_CHECKSUMS: usize = 16;
/// Save slots one checksum may be repeated for.
pub const MAX_SLOTS: u32 = 64;
/// The largest save [`find`] searches.
pub const MAX_FIND_BYTES: usize = 512 * 1024;
/// Candidates [`find`] returns at most.
pub const MAX_FOUND: usize = 50;
/// Changed places [`find`] tries per algorithm; more means the copies differ
/// too much to search them all.
const MAX_PLACES: usize = 4096;
/// The shortest range a found checksum may cover.
const MIN_COVERED: usize = 8;
/// How far before a checksum a range counting it as zero may start.
const ENCLOSING_WINDOW: usize = 64;

const CRC16_CCITT: crc::Crc<u16> = crc::Crc::<u16>::new(&crc::CRC_16_IBM_3740);
const CRC16_XMODEM: crc::Crc<u16> = crc::Crc::<u16>::new(&crc::CRC_16_XMODEM);
const CRC16_ARC: crc::Crc<u16> = crc::Crc::<u16>::new(&crc::CRC_16_ARC);

/// One checksum the game keeps in its save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateChecksum {
    pub name: String,
    /// Where the checksum is kept, in bytes from the start of the file (in
    /// the first slot, when repeated).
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
    /// The same checksum for several save slots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Repeat>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub start: u64,
    pub end: u64,
}

/// Save slots a checksum is repeated for: slot `n` is the first moved on by
/// `n` times `stride` bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repeat {
    pub count: u32,
    pub stride: u64,
    /// Bytes (positioned in the first slot) a slot holds while it is in use;
    /// a slot without them is neither checked nor written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<Marker>,
}

/// The checksum algorithms games commonly use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Algorithm {
    /// 8-bit sum of the bytes.
    Sum8,
    /// 16-bit sum of the bytes.
    Sum16,
    /// 16-bit sum of 16-bit words.
    Words16,
    /// 32-bit sum of 32-bit words.
    Words32,
    /// The 16-bit sum of 16-bit words in the upper half, their exclusive-or
    /// in the lower.
    AddXor32,
    /// CRC-16/CCITT-FALSE (IBM-3740).
    Crc16Ccitt,
    /// CRC-16/XMODEM.
    Crc16Xmodem,
    /// CRC-16/ARC.
    Crc16Arc,
    /// The usual CRC-32 (zlib, PNG, ZIP).
    Crc32,
}

/// What is done to the result before it is stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Finish {
    #[default]
    None,
    /// Every bit flipped.
    Invert,
    /// Subtracted from this total, so the bytes and the checksum add up to
    /// it (zero, or a value the game chose).
    Total(u64),
}

impl Finish {
    fn is_none(&self) -> bool {
        *self == Finish::None
    }

    fn apply(self, value: u64, mask: u64) -> u64 {
        match self {
            Self::None => value,
            Self::Invert => !value & mask,
            Self::Total(total) => total.wrapping_sub(value) & mask,
        }
    }
}

impl Algorithm {
    pub const ALL: [Algorithm; 9] = [
        Algorithm::Sum8,
        Algorithm::Sum16,
        Algorithm::Words16,
        Algorithm::Words32,
        Algorithm::AddXor32,
        Algorithm::Crc16Ccitt,
        Algorithm::Crc16Xmodem,
        Algorithm::Crc16Arc,
        Algorithm::Crc32,
    ];

    /// Bytes the stored checksum takes.
    pub fn width(self) -> usize {
        match self {
            Self::Sum8 => 1,
            Self::Sum16 | Self::Words16 | Self::Crc16Ccitt | Self::Crc16Xmodem | Self::Crc16Arc => {
                2
            }
            Self::Words32 | Self::AddXor32 | Self::Crc32 => 4,
        }
    }

    /// Bytes per word it adds up (1 for byte sums and CRCs).
    pub fn word(self) -> usize {
        match self {
            Self::Words16 | Self::AddXor32 => 2,
            Self::Words32 => 4,
            _ => 1,
        }
    }

    fn mask(self) -> u64 {
        (1u64 << (8 * self.width())) - 1
    }

    fn is_crc(self) -> bool {
        matches!(
            self,
            Self::Crc16Ccitt | Self::Crc16Xmodem | Self::Crc16Arc | Self::Crc32
        )
    }

    /// The checksum of `bytes`, before any finish.
    pub fn of(self, bytes: &[u8], order: ByteOrder) -> u64 {
        match self {
            Self::Sum8 => bytes.iter().map(|b| u64::from(*b)).sum::<u64>() & 0xFF,
            Self::Sum16 => bytes.iter().map(|b| u64::from(*b)).sum::<u64>() & 0xFFFF,
            Self::Words16 => bytes.chunks_exact(2).map(|w| word(w, order)).sum::<u64>() & 0xFFFF,
            Self::Words32 => {
                bytes.chunks_exact(4).map(|w| word(w, order)).sum::<u64>() & 0xFFFF_FFFF
            }
            Self::AddXor32 => {
                let (sum, mix) = bytes
                    .chunks_exact(2)
                    .map(|w| word(w, order))
                    .fold((0u64, 0u64), |(s, x), w| (s + w, x ^ w));
                (sum & 0xFFFF) << 16 | mix
            }
            Self::Crc16Ccitt => u64::from(CRC16_CCITT.checksum(bytes)),
            Self::Crc16Xmodem => u64::from(CRC16_XMODEM.checksum(bytes)),
            Self::Crc16Arc => u64::from(CRC16_ARC.checksum(bytes)),
            Self::Crc32 => {
                let mut crc = Crc32::new();
                crc.update(bytes);
                u64::from(crc.finish())
            }
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::Sum8 => "8-bit sum of the bytes",
            Self::Sum16 => "16-bit sum of the bytes",
            Self::Words16 => "16-bit sum of 2-byte words",
            Self::Words32 => "32-bit sum of 4-byte words",
            Self::AddXor32 => "sum and exclusive-or of 2-byte words",
            Self::Crc16Ccitt => "CRC-16 (CCITT)",
            Self::Crc16Xmodem => "CRC-16 (XMODEM)",
            Self::Crc16Arc => "CRC-16 (ARC)",
            Self::Crc32 => "CRC-32",
        }
    }
}

/// One word's value in the given order.
fn word(chunk: &[u8], order: ByteOrder) -> u64 {
    let fold = |sum: u64, byte: &u8| sum << 8 | u64::from(*byte);
    match order {
        ByteOrder::Big => chunk.iter().fold(0, fold),
        ByteOrder::Little => chunk.iter().rev().fold(0, fold),
    }
}

impl TemplateChecksum {
    pub fn width(&self) -> usize {
        self.algorithm.width()
    }

    /// Where the stored checksum is (in the first slot).
    pub fn place(&self) -> Range<usize> {
        let at = self.at as usize;
        at..at + self.width()
    }

    fn covered(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }

    /// The value the game expects, from `save` as it is (first slot).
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

    /// The value stored in `save` (first slot).
    pub fn stored(&self, save: &[u8]) -> u64 {
        word(&save[self.place()], self.order)
    }

    pub fn ok(&self, save: &[u8]) -> bool {
        self.stored(save) == self.expected(save)
    }

    /// Stores the expected value in `save` (first slot).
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

    /// Slot `index` as a checksum of its own (not repeated).
    fn slot(&self, index: u32) -> TemplateChecksum {
        let Some(repeat) = &self.repeat else {
            return self.clone();
        };
        let by = u64::from(index) * repeat.stride;
        TemplateChecksum {
            name: format!("{}, slot {}", self.name.trim(), index + 1),
            at: self.at + by,
            start: self.start + by,
            end: self.end + by,
            gap: self.gap.map(|gap| Span {
                start: gap.start + by,
                end: gap.end + by,
            }),
            repeat: None,
            ..self.clone()
        }
    }

    /// Every slot, in use or not.
    pub fn slots(&self) -> Vec<TemplateChecksum> {
        let count = self.repeat.as_ref().map_or(1, |repeat| repeat.count);
        (0..count).map(|index| self.slot(index)).collect()
    }

    /// The slots in use in `save`: all of them, or those holding the marker.
    pub fn in_use(&self, save: &[u8]) -> Vec<TemplateChecksum> {
        let marker = self
            .repeat
            .as_ref()
            .and_then(|repeat| repeat.marker.as_ref())
            .and_then(|marker| Some((marker.at, marker_bytes(marker).ok()?)));
        let stride = self.repeat.as_ref().map_or(0, |repeat| repeat.stride);
        (0..self.repeat.as_ref().map_or(1, |repeat| repeat.count))
            .filter(|index| {
                marker.as_ref().is_none_or(|(at, bytes)| {
                    let at = (at + u64::from(*index) * stride) as usize;
                    save.get(at..at + bytes.len()) == Some(bytes.as_slice())
                })
            })
            .map(|index| self.slot(index))
            .collect()
    }

    /// In words, for people who do not read offsets.
    pub fn summary(&self) -> String {
        match &self.repeat {
            Some(repeat) => format!(
                "A {} for each of {} save slots",
                self.algorithm.describe(),
                repeat.count
            ),
            None => format!(
                "A {} over {} bytes",
                self.algorithm.describe(),
                self.end.saturating_sub(self.start)
            ),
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
            Finish::None => String::new(),
            Finish::Invert => ", inverted".into(),
            Finish::Total(0) => ", subtracted from zero".into(),
            Finish::Total(total) => format!(", subtracted from {total}"),
        };
        let gap = match self.gap {
            Some(gap) if gap.start <= self.at && self.at < gap.end => {
                " (counting itself as zero)".to_string()
            }
            Some(gap) => format!(" (counting bytes {} to {} as zero)", gap.start, gap.end - 1),
            None => String::new(),
        };
        let repeat = match &self.repeat {
            None => String::new(),
            Some(repeat) => format!(
                "; repeated for {} save slots, each {} bytes after the last{}",
                repeat.count,
                repeat.stride,
                if repeat.marker.is_some() {
                    ", a slot counting only while it holds its marker"
                } else {
                    ""
                }
            ),
        };
        format!(
            "Position {}: {}, covering bytes {} to {}{gap}{order}{finish}{repeat}",
            self.at,
            self.algorithm.describe(),
            self.start,
            self.end.saturating_sub(1),
        )
    }

    /// Whether it fits a save of `size` bytes, in every slot.
    pub fn check(&self, size: u64) -> Result<(), TemplateError> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > super::MAX_TEXT_CHARS {
            return refuse("a checksum needs a short name");
        }
        if let Some(repeat) = &self.repeat {
            if !(2..=MAX_SLOTS).contains(&repeat.count) || repeat.stride == 0 {
                return refuse(format!(
                    "checksum “{name}” must repeat for 2 to {MAX_SLOTS} slots, a whole number \
                     of bytes apart"
                ));
            }
            let span = self.end.max(self.at + self.width() as u64) - self.start.min(self.at);
            if repeat.stride < span {
                return refuse(format!(
                    "the slots of checksum “{name}” would overlap: they must be at least {span} \
                     bytes apart"
                ));
            }
            if let Some(marker) = &repeat.marker {
                let bytes = marker_bytes(marker)?;
                let last = u64::from(repeat.count - 1) * repeat.stride;
                if (marker.at + last).saturating_add(bytes.len() as u64) > size {
                    return refuse(format!(
                        "the slot marker of checksum “{name}” lies past the end of the save"
                    ));
                }
            }
        }
        for slot in self.slots() {
            slot.check_one(name, size)?;
        }
        Ok(())
    }

    fn check_one(&self, name: &str, size: u64) -> Result<(), TemplateError> {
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
    /// Matches every copy, but is short enough to match by chance: add a
    /// copy.
    pub weak: bool,
    /// Another, different rule fits the same place in every copy too: these
    /// copies cannot tell which is right, so neither is offered for use.
    pub ambiguous: bool,
    /// Where the covered range starts (or ends) cannot be told exactly: the
    /// bytes between these positions are blank in every copy. The widest
    /// range is used.
    pub uncertain: Option<Span>,
    /// Plain-language remarks (a slot left out, and why).
    pub notes: Vec<String>,
}

/// What [`find`] found, and what it could not settle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Findings {
    pub found: Vec<FoundChecksum>,
    /// Limits met while searching, in plain language.
    pub limits: Vec<String>,
}

/// Running totals of one copy's words, so the sum (and exclusive-or) of any
/// word-aligned range is a difference of two entries.
struct Totals {
    word: usize,
    sum: Vec<u64>,
    mix: Vec<u64>,
}

impl Totals {
    fn new(copy: &[u8], word_size: usize, order: ByteOrder) -> Self {
        let mut totals = Totals {
            word: word_size,
            sum: Vec::with_capacity(copy.len() / word_size + 1),
            mix: Vec::with_capacity(copy.len() / word_size + 1),
        };
        totals.sum.push(0);
        totals.mix.push(0);
        for chunk in copy.chunks_exact(word_size) {
            let value = word(chunk, order);
            totals.sum.push(totals.sum.last().unwrap() + value);
            totals.mix.push(totals.mix.last().unwrap() ^ value);
        }
        totals
    }

    fn sum(&self, range: &Range<usize>) -> u64 {
        self.sum[range.end / self.word] - self.sum[range.start / self.word]
    }

    fn mix(&self, range: &Range<usize>) -> u64 {
        self.mix[range.end / self.word] ^ self.mix[range.start / self.word]
    }

    /// The algorithm's value over `covered` with `zero` counted as zero.
    fn value(
        &self,
        algorithm: Algorithm,
        covered: &Range<usize>,
        zero: Option<&Range<usize>>,
    ) -> u64 {
        let mut sum = self.sum(covered);
        let mut mix = self.mix(covered);
        if let Some(zero) = zero {
            sum -= self.sum(zero);
            mix ^= self.mix(zero);
        }
        match algorithm {
            Algorithm::AddXor32 => (sum & 0xFFFF) << 16 | mix,
            _ => sum & algorithm.mask(),
        }
    }
}

/// One way a checksum at a place may cover the save.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Form {
    /// The range just before it.
    Before,
    /// The range just after it.
    After,
    /// A range around it, counting itself as zero.
    Around,
}

/// Looks for checksums in copies of one save (all the same size, made at
/// different moments).
///
/// A checksum is a place whose stored value changes between the copies and
/// is, in every copy, one catalogue algorithm (with no finish, inverted, or
/// subtracted from zero) over a range of the save: the range just before or
/// just after it, or one around it counting itself as zero. Ranges may start
/// and end anywhere, so a checksum per save slot is found as well as one for
/// the whole file; checksums found at regular distances become one rule
/// repeated for every slot, with a marker if some slots are evidently not in
/// use. CRCs are tried over everything before or after a place only.
///
/// Nothing is guessed: two different rules fitting the same place are both
/// marked ambiguous, a range whose edge lies somewhere in blank bytes says
/// so, and short checksums are marked weak.
pub fn find(copies: &[&[u8]]) -> Result<Findings, String> {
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
    let mut findings = Findings::default();
    let mut found = Vec::new();
    for algorithm in Algorithm::ALL {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            if algorithm.width() == 1 && order == ByteOrder::Big {
                continue;
            }
            let places = changed_places(copies, algorithm.width(), algorithm.word());
            if places.len() > MAX_PLACES {
                let limit = "The copies differ in too many places to search every one for a \
                             checksum: add copies made closer together (one small change apart)."
                    .to_string();
                if !findings.limits.contains(&limit) {
                    findings.limits.push(limit);
                }
            }
            let places = &places[..places.len().min(MAX_PLACES)];
            if algorithm.is_crc() {
                found.extend(find_crc(copies, algorithm, order, places));
            } else {
                found.extend(find_sum(copies, algorithm, order, places));
            }
        }
    }
    let found = dedupe(copies, found);
    // Slots first: a rule holding with the same layout in several slots is
    // far stronger evidence than any one place, where copies that differ by
    // one small change let many ranges fit by chance. Candidates at places a
    // repeated rule explains are dropped; ambiguity is judged on the rest.
    let found = repeated(copies, found);
    let explained: Vec<Range<usize>> = found
        .iter()
        .filter(|f| f.checksum.repeat.is_some())
        .flat_map(|f| f.checksum.slots())
        .map(|slot| slot.place())
        .collect();
    let found: Vec<FoundChecksum> = found
        .into_iter()
        .filter(|f| {
            f.checksum.repeat.is_some()
                || !explained
                    .iter()
                    .any(|p| p.start < f.checksum.place().end && f.checksum.place().start < p.end)
        })
        .collect();
    let found = mark_ambiguous(copies, found);
    // Only rules that show at least two different stored values over data
    // that is not filler are offered; the rest only help find repeats.
    let mut found: Vec<FoundChecksum> = found
        .into_iter()
        .filter_map(|mut f| {
            let shown = evidence(copies, &f.checksum);
            if shown < 2 {
                return None;
            }
            f.weak = f.checksum.width() == 1 && shown < 4;
            Some(f)
        })
        .collect();
    found.sort_by_key(|f| {
        (
            f.ambiguous,
            f.weak,
            std::cmp::Reverse(f.checksum.repeat.as_ref().map_or(1, |r| r.count)),
            std::cmp::Reverse(f.checksum.width()),
            f.checksum.at,
            f.checksum.start,
        )
    });
    found.truncate(MAX_FOUND);
    if found.iter().any(|f| f.ambiguous) {
        findings.limits.push(
            "Some places fit more than one checksum rule in every copy. EmuWiz does not pick one: \
             add another copy, made after a different change, to tell them apart."
                .into(),
        );
    }
    findings.found = found;
    Ok(findings)
}

/// Word-aligned places whose bytes differ between the copies.
fn changed_places(copies: &[&[u8]], width: usize, step: usize) -> Vec<usize> {
    let first = copies[0];
    (0..=first.len().saturating_sub(width))
        .step_by(step)
        .filter(|&at| {
            copies[1..]
                .iter()
                .any(|copy| copy[at..at + width] != first[at..at + width])
        })
        .collect()
}

fn found(checksum: TemplateChecksum, weak: bool, uncertain: Option<Span>) -> FoundChecksum {
    FoundChecksum {
        checksum,
        weak,
        ambiguous: false,
        uncertain,
        notes: Vec::new(),
    }
}

fn shape(
    algorithm: Algorithm,
    order: ByteOrder,
    finish: Finish,
    at: usize,
    covered: Range<usize>,
    zero: Option<Range<usize>>,
) -> TemplateChecksum {
    TemplateChecksum {
        name: "Checksum".into(),
        at: at as u64,
        start: covered.start as u64,
        end: covered.end as u64,
        gap: zero.map(|zero| Span {
            start: zero.start as u64,
            end: zero.end as u64,
        }),
        algorithm,
        order,
        finish,
        repeat: None,
    }
}

/// Sums: every start (or end) at once, through running totals.
fn find_sum(
    copies: &[&[u8]],
    algorithm: Algorithm,
    order: ByteOrder,
    places: &[usize],
) -> Vec<FoundChecksum> {
    let size = copies[0].len();
    let word_size = algorithm.word();
    let width = algorithm.width();
    let mask = algorithm.mask();
    let totals: Vec<Totals> = copies
        .iter()
        .map(|copy| Totals::new(copy, word_size, order))
        .collect();
    let end = size - size % word_size;
    // The sum part the lookups match on.
    let part_mask = if algorithm == Algorithm::AddXor32 {
        0xFFFF
    } else {
        mask
    };
    let mut by_total: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, total) in totals[0].sum.iter().enumerate() {
        by_total
            .entry(total & part_mask)
            .or_default()
            .push(index * word_size);
    }
    let finishes: &[Finish] = if algorithm == Algorithm::AddXor32 {
        &[Finish::None]
    } else {
        &[Finish::None, Finish::Invert, Finish::Total(0)]
    };
    // A free start or end needs a check wide enough not to match by chance.
    let free_ranges = width >= 2;
    let lookup = |key: u64| -> &[usize] {
        by_total
            .get(&(key & part_mask))
            .map_or(&[][..], Vec::as_slice)
    };
    let mut out = Vec::new();
    for &at in places {
        let place = at..at + width;
        let stored_in: Vec<u64> = copies
            .iter()
            .map(|copy| word(&copy[place.clone()], order))
            .collect();
        let stored = stored_in[0];
        for &finish in finishes {
            // The raw sum part copy 0 needs.
            let raw = match finish {
                Finish::None => stored,
                Finish::Invert => !stored & mask,
                Finish::Total(total) => total.wrapping_sub(stored) & mask,
            };
            let target = if algorithm == Algorithm::AddXor32 {
                raw >> 16
            } else {
                raw
            };
            // Checked through the running totals alone: no range is built
            // for a start or end that does not fit every copy.
            let agrees = |covered: &Range<usize>, zero: Option<&Range<usize>>| {
                totals.iter().zip(&stored_in).all(|(totals, stored)| {
                    finish.apply(totals.value(algorithm, covered, zero), mask) == *stored
                })
            };
            let mut tried: Vec<(
                Form,
                Vec<usize>,
                Box<dyn Fn(usize) -> (Range<usize>, Option<Range<usize>>)>,
            )> = Vec::new();
            // Before: [s, at).
            if at % word_size == 0 && at >= MIN_COVERED {
                let starts: Vec<usize> = if free_ranges {
                    lookup(totals[0].sum[at / word_size].wrapping_sub(target))
                        .iter()
                        .copied()
                        .filter(|&s| s + MIN_COVERED <= at && agrees(&(s..at), None))
                        .collect()
                } else {
                    vec![0]
                };
                tried.push((Form::Before, starts, Box::new(move |s| (s..at, None))));
            }
            // After: [at + width, e).
            let after = at + width;
            if after % word_size == 0 && after + MIN_COVERED <= end {
                let ends: Vec<usize> = if free_ranges {
                    lookup(totals[0].sum[after / word_size].wrapping_add(target))
                        .iter()
                        .copied()
                        .filter(|&e| e >= after + MIN_COVERED && agrees(&(after..e), None))
                        .collect()
                } else {
                    vec![end]
                };
                tried.push((Form::After, ends, Box::new(move |e| (after..e, None))));
            }
            // Around, counting itself as zero: [s, e) with s close before.
            if at % word_size == 0 && after % word_size == 0 {
                let own = totals[0].sum(&place);
                let mut pairs = Vec::new();
                let starts: Vec<usize> = if free_ranges {
                    let lowest = at.saturating_sub(ENCLOSING_WINDOW);
                    (lowest - lowest % word_size..at)
                        .step_by(word_size)
                        .collect()
                } else {
                    vec![0]
                };
                for s in starts {
                    let base = totals[0].sum[s / word_size].wrapping_add(own);
                    let ends: &[usize] = if free_ranges {
                        lookup(base.wrapping_add(target))
                    } else {
                        &[end]
                    };
                    // Strictly around: starting at or ending just after
                    // itself is the before or after form again.
                    for &e in ends {
                        if s < at
                            && e > after
                            && e - s >= MIN_COVERED + width
                            && agrees(&(s..e), Some(&place))
                        {
                            pairs.push(s * (end + 1) + e);
                        }
                    }
                }
                let stride = end + 1;
                tried.push((
                    Form::Around,
                    pairs,
                    Box::new(move |pair| {
                        let (s, e) = (pair / stride, pair % stride);
                        (s..e, Some(at..after))
                    }),
                ));
            }
            for (form, keys, range_of) in tried {
                let mut hits: Vec<(Range<usize>, Option<Range<usize>>)> = keys
                    .into_iter()
                    .map(|key| range_of(key))
                    .filter(|(covered, zero)| {
                        agrees(covered, zero.as_ref())
                            && shape(algorithm, order, finish, at, covered.clone(), zero.clone())
                                .check(size as u64)
                                .is_ok()
                    })
                    .collect();
                hits.sort_by_key(|(covered, _)| (covered.start, covered.end));
                for group in blank_runs(&totals, form, hits) {
                    let (covered, zero, uncertain) = group;
                    // A range holding a single word of data is a copied
                    // value, not a checksum.
                    if !holds_data(copies, &covered, zero.as_ref(), word_size, &uncertain) {
                        continue;
                    }
                    let checksum = shape(algorithm, order, finish, at, covered, zero);
                    if copies.iter().all(|copy| checksum.ok(copy)) {
                        out.push(found(checksum, width == 1 && copies.len() < 3, uncertain));
                    }
                }
            }
        }
    }
    out
}

/// Hits whose free edge differs only across bytes blank in every copy
/// describe the same checksum: one candidate each, widest range, with the
/// span its edge could lie in.
fn blank_runs(
    totals: &[Totals],
    form: Form,
    hits: Vec<(Range<usize>, Option<Range<usize>>)>,
) -> Vec<(Range<usize>, Option<Range<usize>>, Option<Span>)> {
    let edge = |covered: &Range<usize>| match form {
        Form::Before => covered.start,
        Form::After | Form::Around => covered.end,
    };
    let blank_between = |a: usize, b: usize| {
        let (a, b) = (a.min(b), a.max(b));
        totals.iter().all(|t| t.sum(&(a..b)) == 0)
    };
    let mut groups: Vec<Vec<(Range<usize>, Option<Range<usize>>)>> = Vec::new();
    for hit in hits {
        match groups.last_mut() {
            Some(group)
                if {
                    let last = &group.last().unwrap().0;
                    // Same fixed edge, free edge across blank bytes only.
                    let fixed_same = match form {
                        Form::Before => last.end == hit.0.end,
                        Form::After => last.start == hit.0.start,
                        Form::Around => last.start == hit.0.start,
                    };
                    fixed_same && blank_between(edge(last), edge(&hit.0))
                } =>
            {
                group.push(hit)
            }
            _ => groups.push(vec![hit]),
        }
    }
    groups
        .into_iter()
        .map(|group| {
            let edges: Vec<usize> = group.iter().map(|(c, _)| edge(c)).collect();
            let (lo, hi) = (*edges.iter().min().unwrap(), *edges.iter().max().unwrap());
            let widest = match form {
                Form::Before => group.iter().min_by_key(|(c, _)| c.start),
                Form::After | Form::Around => group.iter().max_by_key(|(c, _)| c.end),
            }
            .unwrap()
            .clone();
            let uncertain = (lo != hi).then_some(Span {
                start: lo as u64,
                end: hi as u64,
            });
            (widest.0, widest.1, uncertain)
        })
        .collect()
}

/// Whether the narrowest range a candidate could have holds more than one
/// word that is not blank in some copy.
fn holds_data(
    copies: &[&[u8]],
    covered: &Range<usize>,
    zero: Option<&Range<usize>>,
    word_size: usize,
    uncertain: &Option<Span>,
) -> bool {
    let mut narrow = covered.clone();
    if let Some(span) = uncertain {
        // The widest range was kept; the narrowest ends at the other edge.
        if narrow.start == span.start as usize {
            narrow.start = span.end as usize;
        } else {
            narrow.end = span.start as usize;
        }
    }
    let data = (narrow.start..narrow.end)
        .step_by(word_size)
        .filter(|&i| zero.is_none_or(|z| !z.contains(&i)))
        .filter(|&i| {
            copies.iter().any(|copy| {
                copy[i..(i + word_size).min(copy.len())]
                    .iter()
                    .any(|b| *b != 0)
            })
        })
        .take(2)
        .count();
    data >= 2
}

/// CRCs over everything before a place (through running CRCs), or
/// everything after it.
fn find_crc(
    copies: &[&[u8]],
    algorithm: Algorithm,
    order: ByteOrder,
    places: &[usize],
) -> Vec<FoundChecksum> {
    let size = copies[0].len();
    let width = algorithm.width();
    let mut out = Vec::new();
    // Running CRC of the first copy, before each position.
    let running: Vec<u64> = match algorithm {
        Algorithm::Crc32 => {
            let mut crc = Crc32::new();
            let mut all = vec![u64::from(crc.clone().finish())];
            for byte in copies[0] {
                crc.update(std::slice::from_ref(byte));
                all.push(u64::from(crc.clone().finish()));
            }
            all
        }
        _ => {
            let crc = match algorithm {
                Algorithm::Crc16Ccitt => &CRC16_CCITT,
                Algorithm::Crc16Xmodem => &CRC16_XMODEM,
                _ => &CRC16_ARC,
            };
            let mut digest = crc.digest();
            let mut all = vec![u64::from(digest.clone().finalize())];
            for byte in copies[0] {
                digest.update(std::slice::from_ref(byte));
                all.push(u64::from(digest.clone().finalize()));
            }
            all
        }
    };
    // Exact CRCs of what follows are costly: only for the first places.
    let mut after_tries = 512usize;
    for &at in places {
        for finish in [Finish::None, Finish::Invert] {
            let stored = word(&copies[0][at..at + width], order);
            let mut layouts = Vec::new();
            if at >= MIN_COVERED && finish.apply(running[at], algorithm.mask()) == stored {
                layouts.push(0..at);
            }
            if at + width + MIN_COVERED <= size && after_tries > 0 {
                after_tries -= 1;
                layouts.push(at + width..size);
            }
            for covered in layouts {
                let checksum = shape(algorithm, order, finish, at, covered, None);
                if copies.iter().all(|copy| checksum.ok(copy)) {
                    out.push(found(checksum, false, None));
                }
            }
        }
    }
    out
}

/// How many different values the checksum holds, over every slot in use in
/// every copy whose covered bytes are real data (not all one value: blank
/// or filler bytes match many rules by construction, and a slot copied
/// unchanged repeats its value). One value shows nothing.
fn evidence(copies: &[&[u8]], checksum: &TemplateChecksum) -> usize {
    let mut values = Vec::new();
    for copy in copies {
        for slot in checksum.in_use(copy) {
            let gap = slot.gap.map(|g| g.start as usize..g.end as usize);
            let mut data = (slot.start as usize..slot.end as usize)
                .filter(|i| gap.as_ref().is_none_or(|g| !g.contains(i)))
                .map(|i| copy[i]);
            let Some(first) = data.next() else { continue };
            if data.all(|b| b == first) {
                continue;
            }
            let value = slot.stored(copy);
            if !values.contains(&value) {
                values.push(value);
            }
        }
    }
    values.len()
}

/// Keeps one of each set of candidates that differ only by bytes blank in
/// every copy (they describe the same checksum), and marks places that more
/// than one truly different rule fits.
fn dedupe(copies: &[&[u8]], found: Vec<FoundChecksum>) -> Vec<FoundChecksum> {
    let counts = |c: &TemplateChecksum, i: usize| {
        (c.start as usize..c.end as usize).contains(&i)
            && c.gap
                .is_none_or(|g| !(g.start as usize..g.end as usize).contains(&i))
    };
    let same = |a: &TemplateChecksum, b: &TemplateChecksum| {
        a.algorithm == b.algorithm
            && a.order == b.order
            && a.finish == b.finish
            && !a.algorithm.is_crc()
            && {
                let from = a.start.min(b.start) as usize;
                let to = a.end.max(b.end) as usize;
                (from..to)
                    .all(|i| counts(a, i) == counts(b, i) || copies.iter().all(|copy| copy[i] == 0))
            }
    };
    let mut kept: Vec<FoundChecksum> = Vec::new();
    // Plain ranges before ranges counting themselves as zero.
    let mut found = found;
    found.sort_by_key(|f| f.checksum.gap.is_some());
    for f in found {
        if let Some(twin) = kept.iter_mut().find(|k| {
            k.checksum.at == f.checksum.at
                && k.checksum.width() == f.checksum.width()
                && (k.checksum == f.checksum || same(&k.checksum, &f.checksum))
        }) {
            // The edge is uncertain if either says so.
            twin.uncertain = twin.uncertain.or(f.uncertain).or_else(|| {
                (twin.checksum != f.checksum).then_some(Span {
                    start: twin.checksum.start.min(f.checksum.start),
                    end: twin.checksum.end.max(f.checksum.end),
                })
            });
            continue;
        }
        kept.push(f);
    }
    kept
}

/// Marks places that more than one different rule with evidence of its own
/// fits.
fn mark_ambiguous(copies: &[&[u8]], mut kept: Vec<FoundChecksum>) -> Vec<FoundChecksum> {
    let mut by_place: HashMap<(u64, usize), usize> = HashMap::new();
    for f in kept.iter().filter(|f| evidence(copies, &f.checksum) >= 2) {
        *by_place
            .entry((f.checksum.at, f.checksum.width()))
            .or_default() += 1;
    }
    for f in &mut kept {
        if by_place
            .get(&(f.checksum.at, f.checksum.width()))
            .is_some_and(|n| *n > 1)
            && evidence(copies, &f.checksum) >= 2
        {
            f.ambiguous = true;
        }
    }
    kept
}

/// Checksums of the same kind found at regular distances become one rule
/// repeated for every slot that has it; slots that do not match in some copy
/// are covered only when a marker tells used slots from the rest.
fn repeated(copies: &[&[u8]], found: Vec<FoundChecksum>) -> Vec<FoundChecksum> {
    let size = copies[0].len() as u64;
    // Same algorithm and gap relative to its place; the range edges are
    // compared as the spans they may lie in (an edge in blank bytes is not
    // known exactly).
    type Key = (Algorithm, ByteOrder, Finish, u8, Option<(i64, i64)>);
    let key = |c: &TemplateChecksum| -> Key {
        let rel = |v: u64| v as i64 - c.at as i64;
        // Which side of its place the range lies on.
        let side = if c.end <= c.at {
            0
        } else if c.start >= c.at + c.width() as u64 {
            1
        } else {
            2
        };
        (
            c.algorithm,
            c.order,
            c.finish,
            side,
            c.gap.map(|g| (rel(g.start), rel(g.end))),
        )
    };
    // (lowest start, highest start, lowest end, highest end), relative.
    let edges = |f: &FoundChecksum| -> (i64, i64, i64, i64) {
        let c = &f.checksum;
        let rel = |v: u64| v as i64 - c.at as i64;
        let (start, end) = (rel(c.start), rel(c.end));
        match f.uncertain {
            Some(span) if c.start == span.start => (start, rel(span.end), end, end),
            Some(span) => (start, start, rel(span.start), end),
            None => (start, start, end, end),
        }
    };
    let mut groups: HashMap<Key, Vec<usize>> = HashMap::new();
    for (index, f) in found.iter().enumerate() {
        // Weak ones too: one slot alone is seldom evidence enough, several
        // slots agreeing are.
        groups.entry(key(&f.checksum)).or_default().push(index);
    }
    let mut used = vec![false; found.len()];
    let mut out = Vec::new();
    let mut groups: Vec<Vec<usize>> = groups.into_values().filter(|g| g.len() >= 2).collect();
    groups.sort();
    // A group may hold more than one set of slots (a main and a backup set
    // at another distance): what one rule leaves is tried again.
    let mut queue = groups;
    while let Some(mut members) = queue.pop() {
        members.sort_by_key(|&i| found[i].checksum.at);
        // The longest run at one distance whose slots all allow a common
        // range (coincidences of the same kind do not).
        let meet = |a: (i64, i64, i64, i64), b: (i64, i64, i64, i64)| {
            let m = (a.0.max(b.0), a.1.min(b.1), a.2.max(b.2), a.3.min(b.3));
            (m.0 <= m.1 && m.2 <= m.3).then_some(m)
        };
        let mut best: Option<(u64, Vec<usize>, (i64, i64, i64, i64))> = None;
        for (a, &first_member) in members.iter().enumerate() {
            for &second_member in &members[a + 1..] {
                let first_at = found[first_member].checksum.at;
                let stride = found[second_member].checksum.at - first_at;
                if stride == 0 {
                    continue;
                }
                let Some(mut common) =
                    meet(edges(&found[first_member]), edges(&found[second_member]))
                else {
                    continue;
                };
                let mut run = vec![first_member, second_member];
                let mut next = found[second_member].checksum.at + stride;
                while let Some((member, joined)) = members.iter().find_map(|&m| {
                    (found[m].checksum.at == next)
                        .then(|| meet(common, edges(&found[m])).map(|j| (m, j)))
                        .flatten()
                }) {
                    run.push(member);
                    common = joined;
                    next += stride;
                }
                if best.as_ref().is_none_or(|(_, r, _)| run.len() > r.len()) {
                    best = Some((stride, run, common));
                }
            }
        }
        let Some((stride, in_run, (s_lo, s_hi, e_lo, e_hi))) = best else {
            continue;
        };
        let first = found[in_run[0]].checksum.at;
        let width = found[in_run[0]].checksum.width() as i64;
        // Widest, but slots may not overlap.
        let start_rel = s_lo;
        let low = start_rel.min(0);
        let end_rel = e_hi.min(low + stride as i64).max(e_lo);
        if end_rel.max(width) - low > stride as i64 {
            continue;
        }
        let mut base = found[in_run[0]].checksum.clone();
        let at = base.at as i64;
        base.start = (at + start_rel) as u64;
        base.end = (at + end_rel) as u64;
        let uncertain = if s_lo < s_hi {
            Some(Span {
                start: (at + s_lo) as u64,
                end: (at + s_hi) as u64,
            })
        } else if e_lo < e_hi {
            Some(Span {
                start: (at + e_lo) as u64,
                end: (at + e_hi) as u64,
            })
        } else {
            None
        };
        // Slots back to the first that fits the file, forward to the last.
        let fits = |offset: i64| {
            let low = base.start.min(base.at) as i64 + offset;
            let high = base.end.max(base.at + base.width() as u64) as i64 + offset;
            low >= 0 && high as u64 <= size
        };
        let mut lead = 0i64;
        while lead < i64::from(MAX_SLOTS) && fits(-(lead + 1) * stride as i64) {
            lead += 1;
        }
        let mut total = 0i64;
        while lead + total < i64::from(MAX_SLOTS) && fits((total - lead) * stride as i64) {
            total += 1;
        }
        let start = base.at as i64 - lead * stride as i64;
        let slot_at = |index: i64| (start + index * stride as i64) as u64;
        let shifted = |index: i64| {
            let by = slot_at(index) as i64 - base.at as i64;
            let move_by = |v: u64| (v as i64 + by) as u64;
            TemplateChecksum {
                at: move_by(base.at),
                start: move_by(base.start),
                end: move_by(base.end),
                gap: base.gap.map(|g| Span {
                    start: move_by(g.start),
                    end: move_by(g.end),
                }),
                ..base.clone()
            }
        };
        // Which slots match in which copies.
        let matches: Vec<Vec<bool>> = (0..total)
            .map(|index| {
                let slot = shifted(index);
                copies.iter().map(|copy| slot.ok(copy)).collect()
            })
            .collect();
        let all = |index: usize| matches[index].iter().all(|m| *m);
        // A slot whose bytes are all zero in every copy: nothing shows
        // whether it is a slot at all.
        let blank = |index: usize| {
            let slot = shifted(index as i64);
            let span = slot.start.min(slot.at) as usize
                ..slot.end.max(slot.at + slot.width() as u64) as usize;
            copies
                .iter()
                .all(|copy| copy[span.clone()].iter().all(|b| *b == 0))
        };
        // The run of slots that match everywhere, around the found ones.
        let found_first = ((first as i64 - start) / stride as i64) as usize;
        let mut low = found_first;
        while low > 0 && all(low - 1) && !blank(low - 1) {
            low -= 1;
        }
        let mut high = found_first;
        while high + 1 < total as usize && all(high + 1) {
            high += 1;
        }
        let mut notes = Vec::new();
        let mut marker = None;
        let mut last = high;
        // Slots right after that run that do not match in some copy: a
        // marker may show they are simply not in use.
        let failing = |index: usize| !all(index);
        if high + 1 < total as usize && failing(high + 1) {
            let mut through = high + 1;
            while through + 1 < total as usize && failing(through + 1) {
                through += 1;
            }
            let in_use: Vec<usize> = (low..=high).filter(|&i| !blank(i)).collect();
            match infer_marker(
                copies,
                &shifted(low as i64),
                stride,
                low..through + 1,
                &in_use,
                &matches,
            ) {
                Some(found_marker) => {
                    // Up to the last slot that holds the marker in some
                    // copy: a slot no copy uses is no evidence of a slot.
                    let bytes = marker_bytes(&found_marker).unwrap_or_default();
                    let holds = |index: usize| {
                        let at = found_marker.at as usize + (index - low) * stride as usize;
                        copies
                            .iter()
                            .any(|copy| copy.get(at..at + bytes.len()) == Some(&bytes[..]))
                    };
                    last = (high + 1..=through)
                        .filter(|&i| holds(i))
                        .max()
                        .unwrap_or(high);
                    marker = Some(found_marker);
                }
                None => notes.push(format!(
                    "Slot {} does not match this rule in every copy, and nothing in the save \
                     shows it is unused, so the rule covers {} slots only.",
                    high - low + 2,
                    high - low + 1
                )),
            }
        }
        // Blank slots at the end are no evidence of more slots.
        while last > low && blank(last) && marker.is_none() {
            last -= 1;
        }
        let count = (last - low + 1) as u32;
        if count < 2 {
            continue;
        }
        let mut checksum = shifted(low as i64);
        let out_first = checksum.at;
        checksum.repeat = Some(Repeat {
            count,
            stride,
            marker,
        });
        if checksum.check(size).is_err()
            || !copies
                .iter()
                .all(|copy| checksum.in_use(copy).iter().all(|slot| slot.ok(copy)))
        {
            continue;
        }
        for &member in &members {
            let at = found[member].checksum.at;
            if at >= checksum.at
                && (at - checksum.at) % stride == 0
                && (at - checksum.at) / stride < u64::from(count)
            {
                used[member] = true;
            }
        }
        let left: Vec<usize> = members.iter().copied().filter(|&m| !used[m]).collect();
        if left.len() >= 2 && left.len() < members.len() {
            queue.push(left);
        }
        out.push(FoundChecksum {
            checksum,
            weak: false,
            ambiguous: false,
            // Relative to the first slot covered.
            uncertain: uncertain.map(|span| {
                let by = (first as i64 - out_first as i64) as u64;
                Span {
                    start: span.start - by,
                    end: span.end - by,
                }
            }),
            notes,
        });
    }
    out.extend(
        found
            .into_iter()
            .zip(used)
            .filter(|(_, used)| !used)
            .map(|(f, _)| f),
    );
    out
}

/// Bytes, at one position in every slot, that every slot in use holds in
/// every copy, and that every slot not matching the rule in some copy lacks
/// there. A slot without them is taken as not in use.
fn infer_marker(
    copies: &[&[u8]],
    first: &TemplateChecksum,
    stride: u64,
    slots: Range<usize>,
    in_use: &[usize],
    matches: &[Vec<bool>],
) -> Option<Marker> {
    let low = first.start.min(first.at) as usize;
    let high = first.end.max(first.at + first.width() as u64) as usize;
    let place = first.place();
    let reference = *in_use.first()?;
    let slot_base = |i: usize| (i - slots.start) as u64 * stride;
    let byte = |copy: &[u8], i: usize, at: usize| copy[at + slot_base(i) as usize];
    let good: Vec<bool> = (low..high)
        .map(|at| {
            if place.contains(&at) {
                return false;
            }
            let value = byte(copies[0], reference, at);
            let held = in_use
                .iter()
                .all(|&i| copies.iter().all(|copy| byte(copy, i, at) == value));
            let lacked = slots.clone().all(|i| {
                copies
                    .iter()
                    .zip(0..)
                    .all(|(copy, c)| matches[i][c] || byte(copy, i, at) != value)
            });
            held && lacked
        })
        .collect();
    // The longest run of such bytes, at least two long and not all blank
    // (a lone or blank byte agreeing could be chance).
    let mut best: Option<(usize, usize)> = None;
    let mut index = 0;
    while index < good.len() {
        if !good[index] {
            index += 1;
            continue;
        }
        let len = good[index..].iter().take_while(|g| **g).count();
        let run: Vec<u8> = (index..index + len)
            .map(|i| byte(copies[0], reference, low + i))
            .collect();
        let plain = run.iter().all(|b| *b == run[0] && (*b == 0 || *b == 0xFF));
        if len >= 2 && !plain && best.is_none_or(|(_, l)| len > l) {
            best = Some((index, len));
        }
        index += len;
    }
    let (start, len) = best?;
    let len = len.min(super::MAX_MARKER_BYTES);
    let at = low + start;
    let hex: String = (at..at + len)
        .map(|i| format!("{:02x}", byte(copies[0], reference, i)))
        .collect();
    Some(Marker { at: at as u64, hex })
}
