//! A save format described by data: where its saves sit, how each is
//! recognised and checksummed, and which values it holds.
//!
//! One [`Definition`] per game. A definition never guesses: a save slot is
//! only offered when the game's own marker is there, and only editable when
//! every checksum of every slot in the file is right. The second copy a game
//! keeps is updated only if it matched the first before the edit.

use super::release::Release;
use super::{
    Checksum, EditError, Field, FieldKind, FormatInfo, Probe, SaveFormat, Value, number, put,
};
use std::ops::Range;

/// How the game's own bytes sit in the file an emulator writes.
#[derive(Clone, Copy)]
pub(super) enum Store {
    /// The whole file, of exactly this size.
    Plain(usize),
    /// The game's bytes, then possibly data an emulator keeps after them (one
    /// of these lengths, such as a cartridge clock), which is left as it is.
    Trailed(usize, &'static [usize]),
    /// Groups of eight bytes stored back to front (GBA EEPROM).
    Swapped8(usize),
    /// Nintendo 64 EEPROM: its own file, or the start of RetroArch's `.srm`.
    N64Eeprom,
    /// Nintendo 64 SRAM, in either byte order.
    N64Sram,
    /// Nintendo 64 flash memory, in either byte order.
    N64Flash,
}

/// The cartridge clock (MBC3) that VBA, VBA-M, mGBA, BGB and SameBoy add after
/// the save: ten 32-bit registers, then the time as 32 or 64 bits. Gambatte and
/// RetroArch's cores keep the clock in a file of its own.
pub(super) const GB_CLOCK: &[usize] = &[0x2C, 0x30];

/// RetroArch's combined Nintendo 64 save.
const N64_SRM: usize = 0x4_8800;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    AsIs,
    Swap4,
    Swap8,
}

/// The part of the file that belongs to the game, and its byte order.
#[derive(Clone, Copy)]
struct Place {
    start: usize,
    len: usize,
    order: Order,
}

impl Place {
    fn unit(self) -> usize {
        match self.order {
            Order::AsIs => 1,
            Order::Swap4 => 4,
            Order::Swap8 => 8,
        }
    }

    fn swap(self, bytes: &mut [u8]) {
        if self.order != Order::AsIs {
            for group in bytes.chunks_exact_mut(self.unit()) {
                group.reverse();
            }
        }
    }

    fn read(self, file: &[u8]) -> Vec<u8> {
        let mut view = file[self.start..self.start + self.len].to_vec();
        self.swap(&mut view);
        view
    }

    fn write(self, file: &mut [u8], mut view: Vec<u8>) {
        self.swap(&mut view);
        put(file, self.start, &view);
    }

    /// Where a range of the game's bytes lies in the file.
    fn in_file(self, range: &Range<usize>) -> Range<usize> {
        let unit = self.unit();
        self.start + range.start / unit * unit..self.start + range.end.next_multiple_of(unit)
    }
}

impl Store {
    fn places(self, file_len: usize) -> Vec<Place> {
        let n64 = |sizes: &[usize], start, len, orders: &[Order]| {
            let start = match file_len {
                N64_SRM => start,
                other if sizes.contains(&other) => 0,
                _ => return Vec::new(),
            };
            let len = if file_len == N64_SRM { len } else { file_len };
            let place = |order: &Order| Place {
                start,
                len,
                order: *order,
            };
            orders.iter().map(place).collect()
        };
        let plain = |size, order| {
            if file_len != size {
                return Vec::new();
            }
            vec![Place {
                start: 0,
                len: size,
                order,
            }]
        };
        match self {
            Self::Plain(size) => plain(size, Order::AsIs),
            Self::Trailed(size, after) => {
                if file_len != size && !after.iter().any(|extra| file_len == size + extra) {
                    return Vec::new();
                }
                vec![Place {
                    start: 0,
                    len: size,
                    order: Order::AsIs,
                }]
            }
            Self::Swapped8(size) => plain(size, Order::Swap8),
            Self::N64Eeprom => n64(&[0x200, 0x800], 0, 0x800, &[Order::AsIs]),
            Self::N64Sram => n64(&[0x8000], 0x2_0800, 0x8000, &[Order::AsIs, Order::Swap4]),
            Self::N64Flash => n64(
                &[0x2_0000],
                0x2_8800,
                0x2_0000,
                &[Order::AsIs, Order::Swap4],
            ),
        }
    }
}

/// One save slot found in the game's bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Slot {
    /// Stable and used in field ids, for example `file1`.
    pub key: String,
    pub name: String,
    /// Field offsets are relative to this.
    pub base: usize,
    /// Everything that belongs to the slot, checksum included.
    pub range: Range<usize>,
}

/// One checksum: the exact bytes the game expects at `at`.
pub(super) struct Sum {
    pub name: &'static str,
    pub at: usize,
    pub expected: Vec<u8>,
}

impl Sum {
    pub(super) fn new(name: &'static str, at: usize, expected: &[u8]) -> Self {
        Self {
            name,
            at,
            expected: expected.to_vec(),
        }
    }

    pub(super) fn ok(&self, view: &[u8]) -> bool {
        view[self.at..self.at + self.expected.len()] == self.expected
    }
}

/// A second copy of some bytes: `from` is repeated at `to`.
pub(super) struct Copy {
    pub from: Range<usize>,
    pub to: usize,
}

/// How a number is stored: whole bytes, then a run of bits inside them.
#[derive(Clone, Copy)]
pub(super) struct Num {
    pub bytes: usize,
    pub big: bool,
    pub shift: u32,
    pub bits: u32,
    /// Binary-coded decimal: each group of four bits is one digit.
    pub bcd: bool,
}

const fn whole(bytes: usize, big: bool) -> Num {
    Num {
        bytes,
        big,
        shift: 0,
        bits: bytes as u32 * 8,
        bcd: false,
    }
}
pub(super) const U8: Num = whole(1, false);
pub(super) const U16: Num = whole(2, false);
pub(super) const U24: Num = whole(3, false);
pub(super) const U32: Num = whole(4, false);
pub(super) const U16BE: Num = whole(2, true);

/// `bytes` bytes of decimal digits, lowest first.
pub(super) const fn bcd(bytes: usize) -> Num {
    Num {
        bcd: true,
        ..whole(bytes, false)
    }
}

/// `bytes` bytes of decimal digits, highest first.
pub(super) const fn bcd_be(bytes: usize) -> Num {
    Num {
        big: true,
        ..bcd(bytes)
    }
}

/// `bits` bits of one byte.
pub(super) const fn bits(shift: u32, bits: u32) -> Num {
    Num {
        bytes: 1,
        big: false,
        shift,
        bits,
        bcd: false,
    }
}

/// `bits` bits of a big-endian 32-bit word.
pub(super) const fn bits32(shift: u32, bits: u32) -> Num {
    Num {
        bytes: 4,
        big: true,
        shift,
        bits,
        bcd: false,
    }
}

impl Num {
    fn raw(self, view: &[u8], at: usize) -> u64 {
        let bytes = &view[at..at + self.bytes];
        let join = |sum: u64, byte: &u8| sum << 8 | u64::from(*byte);
        if self.big {
            bytes.iter().fold(0, join)
        } else {
            bytes.iter().rev().fold(0, join)
        }
    }

    fn mask(self) -> u64 {
        ((1 << self.bits) - 1) << self.shift
    }

    pub(super) fn get(self, view: &[u8], at: usize) -> u64 {
        let stored = (self.raw(view, at) & self.mask()) >> self.shift;
        if self.bcd { from_bcd(stored) } else { stored }
    }

    /// Whether what is stored is decimal digits (always, for a plain number).
    pub(super) fn digits(self, view: &[u8], at: usize) -> bool {
        !self.bcd || (0..self.bytes * 2).all(|n| self.raw(view, at) >> (4 * n) & 0xF <= 9)
    }

    /// `value` must fit; a field's range guarantees it.
    pub(super) fn set(self, view: &mut [u8], at: usize, value: u64) {
        let value = if self.bcd { to_bcd(value) } else { value };
        let raw = self.raw(view, at) & !self.mask() | (value << self.shift) & self.mask();
        for index in 0..self.bytes {
            let place = if self.big {
                self.bytes - 1 - index
            } else {
                index
            };
            view[at + place] = (raw >> (8 * index)) as u8;
        }
    }
}

fn from_bcd(stored: u64) -> u64 {
    (0..16)
        .rev()
        .fold(0, |sum, n| sum * 10 + (stored >> (4 * n) & 0xF))
}

fn to_bcd(mut value: u64) -> u64 {
    let mut out = 0;
    for n in 0..16 {
        out |= (value % 10) << (4 * n);
        value /= 10;
    }
    out
}

pub(super) type Options = &'static [(u64, &'static str)];

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Number(u64, u64),
    /// The most depends on the save (for example an upgrade).
    Limited(u64, fn(&[u8], usize) -> u64),
    Choice(Options),
    /// One or more bits that are all set or all clear.
    Flag,
    /// `first` when owned, `second` when not (item slots).
    Owned(u64, u64),
    Shown,
}

/// One value, relative to its slot (or to its entry in a list).
#[derive(Clone, Copy)]
pub(super) struct Item {
    pub id: &'static str,
    pub label: &'static str,
    pub at: usize,
    pub num: Num,
    pub kind: Kind,
    /// Other places the game keeps the same fact. Runs after the write, with
    /// the slot's base (or the list entry's).
    pub after: Option<fn(&mut [u8], usize)>,
}

pub(super) const fn item(
    id: &'static str,
    label: &'static str,
    at: usize,
    num: Num,
    kind: Kind,
) -> Item {
    Item {
        id,
        label,
        at,
        num,
        kind,
        after: None,
    }
}

pub(super) const fn count(
    id: &'static str,
    label: &'static str,
    at: usize,
    num: Num,
    max: u64,
) -> Item {
    item(id, label, at, num, Kind::Number(0, max))
}

/// One bit. The id is the place, so it stays stable.
pub(super) const fn flag(id: &'static str, label: &'static str, at: usize, bit: u32) -> Item {
    item(id, label, at, bits(bit, 1), Kind::Flag)
}

impl Item {
    pub(super) const fn then(mut self, after: fn(&mut [u8], usize)) -> Self {
        self.after = Some(after);
        self
    }
}

/// A titled list of values, once per slot or once per entry.
pub(super) struct Group {
    pub title: &'static str,
    /// Entry names; empty for a group that is not repeated.
    pub entries: &'static [&'static str],
    pub stride: usize,
    /// Whether the save really has this entry.
    pub present: fn(&[u8], &Slot, usize) -> bool,
    pub items: &'static [Item],
}

pub(super) const fn group(title: &'static str, items: &'static [Item]) -> Group {
    Group {
        title,
        entries: &[],
        stride: 0,
        present: always,
        items,
    }
}

fn always(_: &[u8], _: &Slot, _: usize) -> bool {
    true
}

pub(super) struct Definition {
    pub info: FormatInfo,
    pub store: Store,
    /// The slots whose marker is present, whatever their checksums say.
    pub slots: Slots,
    pub sums: Sums,
    pub copies: Copies,
    /// Values the game itself could have written.
    pub sane: fn(&[u8], &Slot) -> bool,
    /// Recognised, but not to be edited.
    pub refuse: fn(&[u8]) -> Option<&'static str>,
    /// The marker alone proves the game, so a wrong checksum may be named
    /// (and repaired on request). Otherwise the checksums are the proof.
    pub marker_is_proof: bool,
    pub groups: &'static [Group],
    pub releases: &'static [Release],
    /// Fields whose edits were not seen in the game.
    pub unseen: &'static [&'static str],
    pub partly: (&'static [&'static str], &'static str),
}

/// Where a game's slots are and how a used one is recognised.
pub(super) enum Slots {
    Rule(SlotRule),
    /// For a layout no rule describes.
    Custom(fn(&[u8]) -> Vec<Slot>),
}

/// `count` slots, `stride` apart from offset 0. Offsets are from a slot's base.
pub(super) struct SlotRule {
    pub count: usize,
    pub stride: usize,
    /// The bytes that belong to a slot, checksum included.
    pub span: (usize, usize),
    /// Bytes the file has once, wherever slots are used (a game's name).
    pub file_marker: Option<(usize, &'static [u8])>,
    /// Bytes every slot place has, used or not: all must be there.
    pub every: Option<(usize, &'static [u8])>,
    /// Bytes a used slot has.
    pub marker: Option<(usize, &'static [u8])>,
    /// A number that is not zero in a used slot.
    pub used: Option<(usize, Num)>,
}

impl SlotRule {
    /// The usual numbering: `file1`, `File 1`.
    pub(super) const fn files(count: usize, stride: usize, span: (usize, usize)) -> Self {
        Self {
            count,
            stride,
            span,
            file_marker: None,
            every: None,
            marker: None,
            used: None,
        }
    }

    pub(super) const fn file_marker(mut self, at: usize, bytes: &'static [u8]) -> Self {
        self.file_marker = Some((at, bytes));
        self
    }

    pub(super) const fn every(mut self, at: usize, bytes: &'static [u8]) -> Self {
        self.every = Some((at, bytes));
        self
    }

    pub(super) const fn marker(mut self, at: usize, bytes: &'static [u8]) -> Self {
        self.marker = Some((at, bytes));
        self
    }

    pub(super) const fn used(mut self, at: usize, num: Num) -> Self {
        self.used = Some((at, num));
        self
    }

    fn find(&self, view: &[u8]) -> Vec<Slot> {
        let has = |at: usize, bytes: &[u8]| view.get(at..at + bytes.len()) == Some(bytes);
        let bases = || (0..self.count).map(|n| (n, n * self.stride));
        let file = self.file_marker.is_none_or(|(at, bytes)| has(at, bytes));
        let every = |(at, bytes): (usize, &[u8])| bases().all(|(_, base)| has(base + at, bytes));
        if !file || !self.every.is_none_or(every) {
            return Vec::new();
        }
        bases()
            .filter(|(_, base)| {
                self.marker.is_none_or(|(at, bytes)| has(base + at, bytes))
                    && self
                        .used
                        .is_none_or(|(at, num)| num.get(view, base + at) != 0)
            })
            .map(|(n, base)| Slot {
                key: format!("file{}", n + 1),
                name: format!("File {}", n + 1),
                base,
                range: base + self.span.0..base + self.span.1,
            })
            .collect()
    }
}

impl Slots {
    pub(super) fn find(&self, view: &[u8]) -> Vec<Slot> {
        match self {
            Self::Rule(rule) => rule.find(view),
            Self::Custom(find) => find(view),
        }
    }
}

/// How a game checks a slot.
pub(super) enum Sums {
    None,
    Rule(&'static [SumRule]),
    Custom(fn(&[u8], &Slot) -> Vec<Sum>),
}

/// One stored checksum. Offsets are from the slot's base.
pub(super) struct SumRule {
    pub name: &'static str,
    pub at: SumAt,
    /// The bytes it covers.
    pub over: (usize, usize),
    /// Bytes inside `over` counted as zero (the checksums themselves).
    pub gap: (usize, usize),
    pub algorithm: Algorithm,
}

/// Where a checksum is kept.
#[derive(Clone, Copy)]
pub(super) enum SumAt {
    /// At this offset from the slot's base.
    Slot(usize),
    /// In a table of every slot's checksum at `start`, for slots `stride`
    /// apart from offset 0.
    Table { start: usize, stride: usize },
}

/// The checksum algorithms games share. Results are stored little-endian.
#[derive(Clone, Copy)]
pub(super) enum Algorithm {
    /// 8-bit sum of the bytes.
    Bytes8,
    /// 16-bit sum of the bytes, starting from `start`.
    Bytes16 { start: u16 },
    /// 16-bit sum of little-endian 16-bit words.
    Words16,
    /// The 16-bit sum of the words above, and their exclusive-or below.
    AddXor32,
    /// 32-bit sum of little-endian 32-bit words, starting from `start`, and
    /// inverted when `invert`.
    Words32 { start: u32, invert: bool },
}

impl Algorithm {
    pub(super) fn of(self, bytes: &[u8]) -> Vec<u8> {
        let words = || {
            bytes
                .chunks_exact(2)
                .map(|word| u16::from_le_bytes([word[0], word[1]]))
        };
        match self {
            Self::Words32 { start, invert } => {
                let sum = bytes
                    .chunks_exact(4)
                    .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
                    .fold(start, u32::wrapping_add);
                if invert { !sum } else { sum }.to_le_bytes().to_vec()
            }
            Self::Bytes8 => vec![bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte))],
            Self::Bytes16 { start } => bytes
                .iter()
                .fold(start, |sum, byte| sum.wrapping_add(u16::from(*byte)))
                .to_le_bytes()
                .to_vec(),
            Self::Words16 => words()
                .fold(0u16, |sum, word| sum.wrapping_add(word))
                .to_le_bytes()
                .to_vec(),
            Self::AddXor32 => {
                let (sum, mix) = words().fold((0u16, 0u16), |(sum, mix), word| {
                    (sum.wrapping_add(word), mix ^ word)
                });
                (u32::from(sum) << 16 | u32::from(mix))
                    .to_le_bytes()
                    .to_vec()
            }
        }
    }
}

impl Sums {
    pub(super) fn of(&self, view: &[u8], slot: &Slot) -> Vec<Sum> {
        match self {
            Self::None => Vec::new(),
            Self::Rule(rules) => rules
                .iter()
                .map(|rule| {
                    let mut over = view[slot.base + rule.over.0..slot.base + rule.over.1].to_vec();
                    let gap = (rule.gap.0.max(rule.over.0), rule.gap.1.min(rule.over.1));
                    if gap.0 < gap.1 {
                        over[gap.0 - rule.over.0..gap.1 - rule.over.0].fill(0);
                    }
                    let expected = rule.algorithm.of(&over);
                    let at = match rule.at {
                        SumAt::Slot(at) => slot.base + at,
                        SumAt::Table { start, stride } => {
                            start + slot.base / stride * expected.len()
                        }
                    };
                    Sum::new(rule.name, at, &expected)
                })
                .collect(),
            Self::Custom(sums) => sums(view, slot),
        }
    }
}

/// A second copy the game keeps of each slot.
pub(super) enum Copies {
    None,
    /// The whole slot again, `offset` bytes after it.
    Whole(usize),
    /// Given the save as it was before the edit, so a rule may follow a copy
    /// only where it is alike.
    Custom(fn(&[u8], &Slot) -> Vec<Copy>),
}

impl Copies {
    pub(super) fn of(&self, view: &[u8], slot: &Slot) -> Vec<Copy> {
        match self {
            Self::None => Vec::new(),
            Self::Whole(offset) => vec![Copy {
                from: slot.range.clone(),
                to: slot.range.start + offset,
            }],
            Self::Custom(copies) => copies(view, slot),
        }
    }
}
pub(super) fn any_values(_: &[u8], _: &Slot) -> bool {
    true
}
pub(super) fn never_refused(_: &[u8]) -> Option<&'static str> {
    None
}

struct Found {
    place: Place,
    view: Vec<u8>,
    slots: Vec<Slot>,
}

impl Definition {
    fn find(&self, file: &[u8]) -> Option<Found> {
        self.store.places(file.len()).into_iter().find_map(|place| {
            let view = place.read(file);
            let slots = self.slots.find(&view);
            (!slots.is_empty()).then_some(Found { place, view, slots })
        })
    }

    fn good(&self, view: &[u8], slot: &Slot) -> bool {
        self.sums.of(view, slot).iter().all(|sum| sum.ok(view))
    }

    /// Whether the game would put this slot right from its second copy.
    fn copy_is_good(&self, view: &[u8], slot: &Slot) -> bool {
        let copies = self.copies.of(view, slot);
        if copies.is_empty() {
            return false;
        }
        let mut restored = view.to_vec();
        for copy in &copies {
            restored.copy_within(copy.to..copy.to + copy.from.len(), copy.from.start);
        }
        self.slots.find(&restored).contains(slot) && self.good(&restored, slot)
    }

    /// Every value of `slot`: its field id, its item, and where it is based.
    fn items<'a>(
        &'a self,
        view: &'a [u8],
        slot: &'a Slot,
    ) -> impl Iterator<Item = (String, String, &'a Item, usize)> + 'a {
        self.groups.iter().flat_map(move |group| {
            let entries = group.entries.len().max(1);
            (0..entries)
                .filter(move |entry| (group.present)(view, slot, *entry))
                .flat_map(move |entry| {
                    let base = slot.base + entry * group.stride;
                    let (title, key) = match group.entries.get(entry) {
                        None => (format!("{}: {}", slot.name, group.title), String::new()),
                        Some(name) => {
                            let title = if group.title.is_empty() {
                                format!("{}: {name}", slot.name)
                            } else {
                                format!("{}: {}: {name}", slot.name, group.title)
                            };
                            (title, format!("{entry}."))
                        }
                    };
                    group.items.iter().map(move |item| {
                        let id = format!("{}.{key}{}", slot.key, item.id);
                        (id, title.clone(), item, base)
                    })
                })
        })
    }

    fn field(view: &[u8], id: String, title: &str, item: &Item, base: usize) -> Field {
        let stored = item.num.get(view, base + item.at);
        let (kind, value) = match item.kind {
            Kind::Number(min, max) => (FieldKind::Number { min, max }, Value::Number(stored)),
            Kind::Limited(min, max) => {
                let max = max(view, base);
                // Nothing to choose from: show it, so it cannot be set wrongly.
                let kind = if max < min || max == 0 {
                    FieldKind::ReadOnly
                } else {
                    FieldKind::Number { min, max }
                };
                (kind, Value::Number(stored))
            }
            Kind::Choice(options) => (FieldKind::Choice(options), Value::Number(stored)),
            Kind::Flag => (FieldKind::Toggle, Value::Toggle(stored != 0)),
            Kind::Owned(have, none) => {
                let kind = if stored == have || stored == none {
                    FieldKind::Toggle
                } else {
                    FieldKind::ReadOnly
                };
                (kind, Value::Toggle(stored == have))
            }
            Kind::Shown => (FieldKind::ReadOnly, Value::Number(stored)),
        };
        Field::new(id, title, item.label, kind, value)
    }
}

impl SaveFormat for Definition {
    fn info(&self) -> FormatInfo {
        self.info
    }

    fn probe(&self, file: &[u8]) -> Probe {
        let Some(Found { view, slots, .. }) = self.find(file) else {
            return Probe::No;
        };
        if let Some(reason) = (self.refuse)(&view) {
            return Probe::Damaged {
                reason: reason.into(),
                repairable: false,
            };
        }
        let mut damaged: Option<(String, bool)> = None;
        for slot in &slots {
            let (reason, repairable) = if !self.good(&view, slot) {
                if !self.marker_is_proof {
                    return Probe::No;
                }
                if self.copy_is_good(&view, slot) {
                    let reason = format!(
                        "{} has a wrong checksum, but its second copy is intact and the game \
                         restores it when the save is loaded",
                        slot.name
                    );
                    (reason, false)
                } else {
                    let reason = format!("{} has a wrong checksum", slot.name);
                    (reason, (self.sane)(&view, slot))
                }
            } else if !(self.sane)(&view, slot) {
                (format!("{} has impossible values", slot.name), false)
            } else {
                continue;
            };
            // A repair covers the whole save, so one slot that must not be
            // repaired rules it out.
            match &damaged {
                Some((_, true)) if !repairable => damaged = Some((reason, false)),
                Some(_) => {}
                None => damaged = Some((reason, repairable)),
            }
        }
        match damaged {
            Some((reason, repairable)) => Probe::Damaged { reason, repairable },
            None => Probe::Valid,
        }
    }

    fn fields(&self, file: &[u8]) -> Vec<Field> {
        let Some(Found { view, slots, .. }) = self.find(file) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for slot in &slots {
            for (id, title, item, base) in self.items(&view, slot) {
                out.push(Self::field(&view, id, &title, item, base));
            }
        }
        out
    }

    fn write(&self, file: &mut [u8], id: &str, value: &Value) -> Result<(), EditError> {
        let unknown = || EditError::UnknownField(id.to_string());
        let Found {
            place,
            mut view,
            slots,
        } = self.find(file).ok_or_else(unknown)?;
        let (item, base) = slots
            .iter()
            .find_map(|slot| {
                self.items(&view, slot)
                    .find(|(other, ..)| other == id)
                    .map(|(_, _, item, base)| (*item, base))
            })
            .ok_or_else(unknown)?;
        let value = number(value)?;
        let value = match item.kind {
            Kind::Shown => return Err(EditError::ReadOnly(item.label.into())),
            Kind::Flag if value != 0 => item.num.mask() >> item.num.shift,
            Kind::Owned(have, none) => {
                if value != 0 {
                    have
                } else {
                    none
                }
            }
            _ => value,
        };
        item.num.set(&mut view, base + item.at, value);
        if let Some(after) = item.after {
            after(&mut view, base);
        }
        place.write(file, view);
        Ok(())
    }

    fn checksums(&self, file: &[u8]) -> Vec<Checksum> {
        let Some(Found { view, slots, .. }) = self.find(file) else {
            return Vec::new();
        };
        let value = |bytes: &[u8]| {
            bytes
                .iter()
                .fold(0u64, |sum, byte| sum << 8 | u64::from(*byte))
        };
        let of = |slot: &Slot| {
            let sums = self.sums.of(&view, slot).into_iter();
            sums.map(|sum| Checksum {
                name: format!("{}: {}", slot.name, sum.name),
                stored: value(&view[sum.at..sum.at + sum.expected.len()]),
                expected: value(&sum.expected),
            })
            .collect::<Vec<_>>()
        };
        slots.iter().flat_map(of).collect()
    }

    fn repair(&self, original: &[u8], file: &mut [u8]) {
        let Some(before) = self.find(original) else {
            return;
        };
        let mut view = before.place.read(file);
        for slot in &before.slots {
            for sum in self.sums.of(&view, slot) {
                put(&mut view, sum.at, &sum.expected);
            }
            // The parts of a second copy belong together (a header holds the
            // checksum of its data), so all of them follow or none does.
            let copies = self.copies.of(&before.view, slot);
            let matched = copies.iter().all(|copy| {
                before.view[copy.from.clone()] == before.view[copy.to..copy.to + copy.from.len()]
            });
            if matched {
                for copy in copies {
                    view.copy_within(copy.from, copy.to);
                }
                // Checksums a custom rule takes from the copies (as Wario
                // Land II's mirrors do) are put again now that they are the
                // slot's bytes again.
                for sum in self.sums.of(&view, slot) {
                    put(&mut view, sum.at, &sum.expected);
                }
            }
        }
        before.place.write(file, view);
    }

    fn editable(&self, file: &[u8]) -> Vec<Range<usize>> {
        let Some(found) = self.find(file) else {
            return Vec::new();
        };
        let of = |slot: &Slot| {
            let mut ranges = vec![slot.range.clone()];
            for sum in self.sums.of(&found.view, slot) {
                ranges.push(sum.at..sum.at + sum.expected.len());
            }
            for copy in self.copies.of(&found.view, slot) {
                ranges.push(copy.to..copy.to + copy.from.len());
            }
            ranges
        };
        let mut ranges: Vec<Range<usize>> = found
            .slots
            .iter()
            .flat_map(of)
            .map(|range| found.place.in_file(&range))
            .collect();
        ranges.sort_by_key(|range| range.start);
        // Touching ranges join, so a change across their border stays allowed.
        let mut joined: Vec<Range<usize>> = Vec::new();
        for range in ranges {
            match joined.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => joined.push(range),
            }
        }
        joined
    }

    fn unseen(&self) -> &'static [&'static str] {
        self.unseen
    }

    fn partly(&self) -> (&'static [&'static str], &'static str) {
        self.partly
    }

    fn releases(&self) -> &'static [Release] {
        self.releases
    }

    fn fits(&self, file: &[u8], release: &Release) -> bool {
        self.find(file)
            .is_some_and(|found| (release.fits)(&found.view))
    }

    fn same_layout(&self, original: &[u8], next: &[u8]) -> bool {
        match (self.find(original), self.find(next)) {
            (Some(before), Some(after)) => {
                before.slots == after.slots && before.place.order == after.place.order
            }
            _ => false,
        }
    }
}
