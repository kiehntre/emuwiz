//! Finding where a value is kept, by comparing saves.
//!
//! The person keeps several copies of a save made at different moments and
//! says what they know about each one: a value seen in the game ("I had 135
//! coins"), or only how it moved since the copy before ("it went up"). Every
//! place in the file whose number agrees with all of that is a candidate.
//! Another copy narrows the list further.
//!
//! The search is the Cheat Finder's own engine (`archivefs-memscan`): each
//! copy is read as one snapshot of a backend that serves the bytes in memory,
//! so exact values, "changed", "increased" and the rest mean exactly what they
//! mean there. Nothing here reads or writes a file: the caller hands over
//! copies of the bytes.

use super::{ByteOrder, Kind, TemplateField};
use crate::save_editor::MAX_SAVE_BYTES;
use archivefs_memscan as memscan;
use memscan::{
    BackendError, BackendReport, Cancellation, CandidateLimits, Capabilities, ContentIdentity,
    FrameCount, InitialScan, MemoryBackend, Narrow, NoProgress, ReadReply, Region, RegionId,
    ScanSpec, Snapshot, SnapshotOptions, ValueType,
};

/// One copy of the save, as it was at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// What the person calls it, for example the file name.
    pub name: String,
    pub bytes: Vec<u8>,
}

/// What the person knows about the value in one copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Clue {
    /// The game showed exactly this.
    Is(u64),
    /// Compared with the copy before this one.
    Changed,
    Unchanged,
    Increased,
    Decreased,
    /// Up or down by exactly this much since the copy before.
    IncreasedBy(u64),
    DecreasedBy(u64),
    /// Nothing is known.
    #[default]
    Unknown,
}

/// A way a number may be stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shape {
    /// 1, 2 or 4 bytes.
    pub size: u8,
    pub order: ByteOrder,
    /// Kept as decimal digits, two to a byte (BCD), as many older games keep
    /// scores, lives and counters they show on screen.
    pub digits: bool,
}

impl Shape {
    /// Every plain number shape.
    pub const ALL: [Shape; 5] = [
        Shape::new(1, ByteOrder::Little),
        Shape::new(2, ByteOrder::Little),
        Shape::new(2, ByteOrder::Big),
        Shape::new(4, ByteOrder::Little),
        Shape::new(4, ByteOrder::Big),
    ];

    /// Every decimal-digit shape.
    pub const DIGITS: [Shape; 5] = [
        Shape::digits(1, ByteOrder::Little),
        Shape::digits(2, ByteOrder::Little),
        Shape::digits(2, ByteOrder::Big),
        Shape::digits(4, ByteOrder::Little),
        Shape::digits(4, ByteOrder::Big),
    ];

    pub const fn new(size: u8, order: ByteOrder) -> Self {
        Self {
            size,
            order,
            digits: false,
        }
    }

    pub const fn digits(size: u8, order: ByteOrder) -> Self {
        Self {
            size,
            order,
            digits: true,
        }
    }

    /// Plain numbers first, then decimal digits.
    pub fn every() -> Vec<Shape> {
        Self::ALL.into_iter().chain(Self::DIGITS).collect()
    }

    fn value_type(self) -> Option<ValueType> {
        match self.size {
            1 => Some(ValueType::U8),
            2 => Some(ValueType::U16),
            4 => Some(ValueType::U32),
            _ => None,
        }
    }

    fn largest(self) -> u64 {
        if self.digits {
            10u64.pow(u32::from(self.size) * 2) - 1
        } else {
            (1u64 << (u32::from(self.size) * 8)) - 1
        }
    }

    /// The stored form of `number`, as memscan compares it.
    fn value(self, number: u64) -> Option<memscan::Value> {
        if number > self.largest() {
            return None;
        }
        let number = if self.digits {
            to_digits(number)
        } else {
            number
        };
        Some(match self.size {
            1 => memscan::Value::U8(u8::try_from(number).ok()?),
            2 => memscan::Value::U16(u16::try_from(number).ok()?),
            4 => memscan::Value::U32(u32::try_from(number).ok()?),
            _ => return None,
        })
    }

    /// The number stored at `at`, if the save is long enough and, for
    /// decimal digits, every half-byte there is a digit.
    pub fn read(self, bytes: &[u8], at: usize) -> Option<u64> {
        let slice = bytes.get(at..at.checked_add(usize::from(self.size))?)?;
        let join = |sum: u64, byte: &u8| sum << 8 | u64::from(*byte);
        let raw = match self.order {
            ByteOrder::Big => slice.iter().fold(0, join),
            ByteOrder::Little => slice.iter().rev().fold(0, join),
        };
        if self.digits {
            from_digits(raw, usize::from(self.size) * 2)
        } else {
            Some(raw)
        }
    }

    /// How the person reads this shape, without hexadecimal.
    pub fn describe(self) -> String {
        let most = self.largest();
        match (self.size, self.order, self.digits) {
            (1, _, true) => format!("1 byte of decimal digits (0 to {most})"),
            (size, ByteOrder::Little, true) => {
                format!("{size} bytes of decimal digits, lowest first (0 to {most})")
            }
            (size, ByteOrder::Big, true) => {
                format!("{size} bytes of decimal digits, highest first (0 to {most})")
            }
            (1, _, false) => "1 byte (0 to 255)".into(),
            (size, ByteOrder::Little, false) => format!("{size} bytes, lowest first (0 to {most})"),
            (size, ByteOrder::Big, false) => format!("{size} bytes, highest first (0 to {most})"),
        }
    }
}

fn to_digits(mut number: u64) -> u64 {
    let mut out = 0;
    for n in 0..16 {
        out |= (number % 10) << (4 * n);
        number /= 10;
    }
    out
}

/// `count` decimal digits, or `None` if any half-byte is not one.
fn from_digits(raw: u64, count: usize) -> Option<u64> {
    (0..count).rev().try_fold(0u64, |sum, n| {
        let digit = raw >> (4 * n) & 0xF;
        (digit <= 9).then_some(sum * 10 + digit)
    })
}

/// One place whose number agrees with everything the person said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Position in the file, counted in bytes from 0.
    pub at: usize,
    pub shape: Shape,
    /// The number there in each copy, in the order given.
    pub values: Vec<u64>,
    /// Number format uncertain: every value seen is 0 to 9, which plain
    /// bytes and decimal digits store identically. Until the format is
    /// chosen ([`Candidate::with_format`]) its value is limited to 0 to 9,
    /// the range both formats write the same way.
    pub uncertain: bool,
    /// Set on a wider reading of a place a narrower candidate reads too,
    /// with the same number in every copy: the narrower size in bytes. Its
    /// extra bytes were 0 in every copy, so copies cannot show whether they
    /// belong to the value, and an edit through it may write over them.
    pub wider_than: Option<u8>,
    /// The narrowest reading of a place that wider candidates read too:
    /// the one to recommend, though the copies do not prove the width.
    pub narrowest: bool,
}

impl Candidate {
    /// What to tell the person when this place fits more than one width,
    /// which further copies cannot settle while the value stays in the
    /// narrower range.
    pub fn width_note(&self) -> Option<String> {
        if let Some(narrow) = self.wider_than {
            let extra = self.shape.size - narrow;
            let top = Shape {
                size: narrow,
                ..self.shape
            }
            .largest();
            return Some(format!(
                "The same place read as {} bytes instead of {narrow}. The extra {extra} \
                 {} 0 in every copy, so more copies cannot show whether {} to this value \
                 unless it goes above {top}. Choosing this size lets an edit write over {}.",
                self.shape.size,
                if extra == 1 { "byte was" } else { "bytes were" },
                if extra == 1 {
                    "it belongs"
                } else {
                    "they belong"
                },
                if extra == 1 { "it" } else { "them" },
            ));
        }
        self.narrowest.then(|| {
            format!(
                "Recommended size: it covers only the bytes this value was seen to use, so \
                 an edit cannot touch what lies beside it. Not proven: if the game can show \
                 more than {}, the value is wider.",
                self.shape.largest()
            )
        })
    }

    /// A template value at this place, ready to be named.
    pub fn field(&self, id: impl Into<String>, label: impl Into<String>) -> TemplateField {
        TemplateField {
            id: id.into(),
            label: label.into(),
            group: String::new(),
            at: self.at as u64,
            size: self.shape.size,
            order: self.shape.order,
            encoding: if self.shape.digits {
                super::Encoding::Bcd
            } else {
                super::Encoding::Binary
            },
            bits: None,
            kind: Kind::Number {
                min: 0,
                max: if self.uncertain {
                    UNCERTAIN_LARGEST
                } else {
                    self.shape.largest()
                },
            },
        }
    }

    /// How the value is kept, in words for the person choosing.
    pub fn describe(&self) -> String {
        if self.uncertain {
            let order = match (self.shape.size, self.shape.order) {
                (1, _) => "1 byte",
                (_, ByteOrder::Little) => "bytes, lowest first",
                (_, ByteOrder::Big) => "bytes, highest first",
            };
            let size = if self.shape.size == 1 {
                String::new()
            } else {
                format!("{} ", self.shape.size)
            };
            format!(
                "{size}{order}. Number format uncertain: plain or decimal digits \
                 (0 to {UNCERTAIN_LARGEST} until you choose)"
            )
        } else {
            self.shape.describe()
        }
    }

    /// The same place with its number format chosen: decimal digits or plain.
    pub fn with_format(&self, digits: bool) -> Candidate {
        Candidate {
            shape: Shape {
                digits,
                ..self.shape
            },
            uncertain: false,
            ..self.clone()
        }
    }
}

/// The largest value an uncertain-format candidate allows: plain bytes and
/// decimal digits store 0 to 9 identically, and nothing above that.
pub const UNCERTAIN_LARGEST: u64 = 9;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    /// Every candidate, of every shape.
    pub total: u64,
    /// The first ones, smallest shapes first, then by position.
    pub candidates: Vec<Candidate>,
    /// Shapes not searched, and why (a known value too large for them).
    pub skipped: Vec<(Shape, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryError(pub String);

impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for DiscoveryError {}

/// Searches `samples` (oldest first) for a number that agrees with every
/// clue. `clues[i]` belongs to `samples[i]`; the first copy's clue can only
/// be a value or [`Clue::Unknown`]. At most `limit` candidates are listed.
pub fn search(
    samples: &[Sample],
    clues: &[Clue],
    shapes: &[Shape],
    limit: usize,
) -> Result<Found, DiscoveryError> {
    let fail = |why: &str| Err(DiscoveryError(why.into()));
    if samples.len() < 2 {
        return fail("add at least two copies of the save, made at different moments");
    }
    if clues.len() != samples.len() {
        return fail("each copy needs its own answer");
    }
    let size = samples[0].bytes.len();
    if size == 0 || size as u64 > MAX_SAVE_BYTES {
        return fail("the save is empty or larger than any supported save");
    }
    if samples.iter().any(|sample| sample.bytes.len() != size) {
        return fail("all copies must be the same size: they should be saves of the same game");
    }
    if !matches!(clues[0], Clue::Is(_) | Clue::Unknown) {
        return fail("the first copy has nothing before it to compare with");
    }
    if clues.iter().all(|clue| *clue == Clue::Unknown) {
        return fail("say what you know about the value in at least one copy");
    }
    let snapshots = samples
        .iter()
        .map(|sample| snapshot(&sample.bytes))
        .collect::<Result<Vec<_>, _>>()?;
    let mut found = Found::default();
    let results = shapes
        .iter()
        .map(|shape| (*shape, search_shape(&snapshots, samples, clues, *shape)))
        .collect::<Vec<_>>();
    // A number that stays at 0 to 9 reads the same as plain bytes and as
    // digits. Offer it once, marked "number format uncertain", so the count
    // is the number of distinct places.
    let key = |c: &Candidate| (c.at, c.shape.size, c.shape.order, c.values.clone());
    let keys = |digits: bool| {
        results
            .iter()
            .filter(|(shape, _)| shape.digits == digits)
            .filter_map(|(_, result)| result.as_ref().ok())
            .flatten()
            .map(key)
            .collect::<std::collections::HashSet<_>>()
    };
    let (plain, digit) = (keys(false), keys(true));
    for (shape, result) in results {
        match result {
            Ok(mut candidates) => {
                if shape.digits {
                    candidates.retain(|c| !plain.contains(&key(c)));
                } else {
                    for c in &mut candidates {
                        c.uncertain = digit.contains(&key(c));
                    }
                }
                found.total += candidates.len() as u64;
                let room = limit.saturating_sub(found.candidates.len());
                candidates.truncate(room);
                found.candidates.extend(candidates);
            }
            Err(Skip(why)) => found.skipped.push((shape, why)),
        }
    }
    mark_widths(&mut found.candidates);
    Ok(found)
}

/// Marks readings of one place that differ only in how many bytes they
/// take: a wider one whose extra (high) bytes were 0 in every copy shows
/// the same numbers as the narrower one, and no copy within the narrower
/// range can part them. The narrowest is the one to recommend, because an
/// edit through it cannot write over the bytes beside the value.
fn mark_widths(list: &mut [Candidate]) {
    // Where the low byte of the number lies under a given byte order.
    let low = |c: &Candidate, order: ByteOrder| match order {
        ByteOrder::Little => c.at,
        ByteOrder::Big => c.at + c.shape.size as usize - 1,
    };
    let same_place = |narrow: &Candidate, wide: &Candidate| {
        narrow.shape.size < wide.shape.size
            && narrow.shape.digits == wide.shape.digits
            // One byte has no order of its own.
            && (narrow.shape.size == 1 || narrow.shape.order == wide.shape.order)
            && low(narrow, wide.shape.order) == low(wide, wide.shape.order)
            && narrow.values == wide.values
    };
    let narrower = (0..list.len())
        .map(|wide| {
            list.iter()
                .filter(|narrow| same_place(narrow, &list[wide]))
                .map(|narrow| narrow.shape.size)
                .min()
        })
        .collect::<Vec<_>>();
    let narrowest = (0..list.len())
        .map(|narrow| {
            narrower[narrow].is_none()
                && (0..list.len()).any(|wide| {
                    narrower[wide] == Some(list[narrow].shape.size)
                        && same_place(&list[narrow], &list[wide])
                })
        })
        .collect::<Vec<_>>();
    for (index, c) in list.iter_mut().enumerate() {
        c.wider_than = narrower[index];
        c.narrowest = narrowest[index];
    }
}

impl Found {
    /// When everything listed is one place read at different widths: the
    /// recommended (narrowest) reading. More copies cannot narrow such a
    /// list, so the person is told that and not asked for another copy.
    pub fn one_place_several_widths(&self) -> Option<&Candidate> {
        if self.total != self.candidates.len() as u64 || self.total < 2 {
            return None;
        }
        let mut places = self.candidates.iter().filter(|c| c.wider_than.is_none());
        let only = places.next()?;
        (places.next().is_none() && only.narrowest).then_some(only)
    }
}

struct Skip(String);

fn search_shape(
    snapshots: &[Snapshot],
    samples: &[Sample],
    clues: &[Clue],
    shape: Shape,
) -> Result<Vec<Candidate>, Skip> {
    let value_type = shape
        .value_type()
        .ok_or_else(|| Skip("only 1, 2 and 4 bytes are searched".into()))?;
    let spec = ScanSpec {
        value_type,
        byte_order: Some(match shape.order {
            ByteOrder::Little => memscan::ByteOrder::Little,
            ByteOrder::Big => memscan::ByteOrder::Big,
        }),
        // Saves keep numbers at any position, not only aligned ones.
        alignment: Some(1),
    };
    let number = |n: u64| {
        shape
            .value(n)
            .ok_or_else(|| Skip(format!("{n} does not fit in {}", shape.describe())))
    };
    let limits = CandidateLimits::default();
    let cancel = Cancellation::new();
    let scan_error = |error: memscan::ScanError| Skip(error.to_string());
    let initial = match clues[0] {
        Clue::Is(n) => InitialScan::Exact(number(n)?),
        _ => InitialScan::Unknown,
    };
    let mut set = memscan::initial_scan(&snapshots[0], &spec, &initial, &limits, &cancel)
        .map_err(scan_error)?;
    // Stored digits keep the order of the numbers they hold, so "went up"
    // and the rest compare the stored form directly. "Up by exactly" does
    // not, so for digits it narrows by direction here and checks the amount
    // on the numbers afterwards.
    for (index, clue) in clues.iter().enumerate().skip(1) {
        let mode = match *clue {
            Clue::Is(n) => Narrow::Exact(number(n)?),
            Clue::Changed => Narrow::Changed,
            Clue::Unchanged => Narrow::Unchanged,
            Clue::Increased => Narrow::Increased,
            Clue::Decreased => Narrow::Decreased,
            Clue::IncreasedBy(n) if shape.digits => {
                number(n)?;
                Narrow::Increased
            }
            Clue::DecreasedBy(n) if shape.digits => {
                number(n)?;
                Narrow::Decreased
            }
            Clue::IncreasedBy(n) => Narrow::IncreasedBy(number(n)?),
            Clue::DecreasedBy(n) => Narrow::DecreasedBy(number(n)?),
            Clue::Unknown => continue,
        };
        set = memscan::narrow(
            &set,
            &snapshots[index - 1],
            &snapshots[index],
            &mode,
            &limits,
            &cancel,
        )
        .map_err(scan_error)?;
    }
    Ok(set
        .iter()
        .filter_map(|candidate| {
            let at = usize::try_from(candidate.address).ok()?;
            let values = samples
                .iter()
                .map(|sample| shape.read(&sample.bytes, at))
                .collect::<Option<Vec<_>>>()?;
            agrees(&values, clues).then_some(Candidate {
                at,
                shape,
                values,
                uncertain: false,
                wider_than: None,
                narrowest: false,
            })
        })
        .collect())
}

/// Whether the numbers agree with every clue (memscan already checked the
/// stored form; this also covers what it cannot see for decimal digits).
fn agrees(values: &[u64], clues: &[Clue]) -> bool {
    values
        .iter()
        .zip(clues)
        .enumerate()
        .all(|(index, (&value, clue))| {
            let before = index.checked_sub(1).map(|i| values[i]);
            match (*clue, before) {
                (Clue::Is(n), _) => value == n,
                (Clue::Changed, Some(b)) => value != b,
                (Clue::Unchanged, Some(b)) => value == b,
                (Clue::Increased, Some(b)) => value > b,
                (Clue::Decreased, Some(b)) => value < b,
                (Clue::IncreasedBy(n), Some(b)) => b.checked_add(n) == Some(value),
                (Clue::DecreasedBy(n), Some(b)) => b.checked_sub(n) == Some(value),
                _ => true,
            }
        })
}

/// What the memscan snapshots of saves are compared by: their size.
fn identity(size: usize) -> ContentIdentity {
    ContentIdentity {
        content_name: format!("save of {size} bytes"),
        content_crc32: None,
    }
}

fn snapshot(bytes: &[u8]) -> Result<Snapshot, DiscoveryError> {
    let mut backend = SaveBytes::new(bytes);
    memscan::take_snapshot(
        &mut backend,
        &identity(bytes.len()),
        None,
        &SnapshotOptions::default(),
        &NoProgress,
        &Cancellation::new(),
    )
    .map_err(|error| DiscoveryError(format!("the copy could not be read: {error}")))
}

/// A memscan backend over bytes already in memory: always "paused", never
/// changing, and with nothing to write.
struct SaveBytes<'a> {
    bytes: &'a [u8],
    regions: [Region; 1],
    capabilities: Capabilities,
}

impl<'a> SaveBytes<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            regions: [Region::unknown(RegionId(0), 0, bytes.len() as u64)],
            capabilities: Capabilities::untested(),
        }
    }
}

impl MemoryBackend for SaveBytes<'_> {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        Ok(BackendReport {
            frontend: "save file".into(),
            frontend_version: None,
            core: "none".into(),
            system_label: None,
            identity: identity(self.bytes.len()),
        })
    }

    fn regions(&self) -> &[Region] {
        &self.regions
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        Ok(identity(self.bytes.len()))
    }

    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        let start = usize::try_from(addr)
            .unwrap_or(usize::MAX)
            .min(self.bytes.len());
        let end = start.saturating_add(max_len).min(self.bytes.len());
        Ok(ReadReply {
            echoed_addr: addr,
            bytes: self.bytes[start..end].to_vec(),
        })
    }

    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        Ok(None)
    }

    fn is_paused(&mut self) -> Result<bool, BackendError> {
        Ok(true)
    }

    fn pause(&mut self) -> Result<(), BackendError> {
        Ok(())
    }

    fn resume(&mut self) -> Result<(), BackendError> {
        Ok(())
    }

    fn frame_advance(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
}
