//! Initial scans and narrowing scans.

use std::fmt;

use crate::candidates::{
    CandidateError, CandidateLimits, CandidateSet, RegionBuilder, RegionCandidates, Repr,
    list_region,
};
use crate::progress::Cancellation;
use crate::region::{ByteOrder, RegionId};
use crate::snapshot::{RegionSnapshot, Snapshot};
use crate::value::{Value, ValueType};

/// What is being searched for and how memory is interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScanSpec {
    pub value_type: ValueType,
    /// The user's byte-order choice. `None` uses each region's own byte order;
    /// a multi-byte scan over a region whose order is unknown then fails.
    pub byte_order: Option<ByteOrder>,
    /// Alignment in bytes. `None` uses the type's natural alignment.
    pub alignment: Option<usize>,
}

impl ScanSpec {
    pub const fn new(value_type: ValueType) -> Self {
        Self {
            value_type,
            byte_order: None,
            alignment: None,
        }
    }

    pub const fn effective_alignment(&self) -> usize {
        match self.alignment {
            Some(a) => a,
            None => self.value_type.natural_alignment(),
        }
    }
}

/// A scan with no previous snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InitialScan {
    /// The value equals this, compared numerically for integers and exactly
    /// (by value, NaN never matching) for floats.
    Exact(Value),
    /// Every aligned slot survives ("I don't know the value yet").
    Unknown,
    /// Floats only: `min <= v <= max`. NaN never matches.
    FloatRange { min: f64, max: f64 },
    /// Floats only: `|v - target| <= tolerance`. NaN never matches.
    FloatTolerance { target: f64, tolerance: f64 },
    /// Floats only: identical bit pattern (matches NaN payloads and signed zeros exactly).
    FloatBitwise(Value),
}

/// A scan comparing the previous snapshot with the current one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Narrow {
    Exact(Value),
    Changed,
    Unchanged,
    Increased,
    Decreased,
    /// Integers only: `current - previous == n` exactly (no wrap-around).
    IncreasedBy(Value),
    /// Integers only: `previous - current == n` exactly (no wrap-around).
    DecreasedBy(Value),
    FloatRange {
        min: f64,
        max: f64,
    },
    FloatTolerance {
        target: f64,
        tolerance: f64,
    },
    FloatBitwise(Value),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError {
    /// A value's type does not match the scan's type.
    TypeMismatch {
        expected: ValueType,
        found: ValueType,
    },
    /// A float-only mode on an integer type, or the reverse.
    ModeNotForType(ValueType),
    /// A multi-byte scan over a region whose byte order is unknown, with no
    /// user choice given.
    ByteOrderRequired(RegionId),
    /// Alignment must be at least 1.
    InvalidAlignment(usize),
    /// A tolerance or range bound is negative, NaN, or `min > max`.
    InvalidFloatBounds,
    /// The two snapshots (or the set and the snapshots) do not describe the
    /// same content and regions.
    NotComparable,
    Candidates(CandidateError),
    Cancelled,
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TypeMismatch { expected, found } => {
                write!(f, "value type {found:?} given for a {expected:?} scan")
            }
            Self::ModeNotForType(t) => write!(f, "this scan mode does not apply to {t:?}"),
            Self::ByteOrderRequired(r) => write!(
                f,
                "region {} has an unknown byte order; choose one for a multi-byte scan",
                r.0
            ),
            Self::InvalidAlignment(a) => write!(f, "alignment {a} is not valid"),
            Self::InvalidFloatBounds => write!(f, "the float range or tolerance is not valid"),
            Self::NotComparable => write!(
                f,
                "the snapshots do not cover the same content and memory regions"
            ),
            Self::Candidates(e) => e.fmt(f),
            Self::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for ScanError {}

impl From<CandidateError> for ScanError {
    fn from(e: CandidateError) -> Self {
        Self::Candidates(e)
    }
}

/// How often (in slots) cancellation is checked inside a region.
const CANCEL_STRIDE: u64 = 1 << 16;

fn region_order(spec: &ScanSpec, rs: &RegionSnapshot) -> Result<ByteOrder, ScanError> {
    let order = spec.byte_order.unwrap_or(rs.region().byte_order.value);
    if spec.value_type.width() > 1 && order == ByteOrder::Unknown {
        return Err(ScanError::ByteOrderRequired(rs.region().id));
    }
    Ok(order)
}

fn slots_in(len: u64, width: usize, align: usize) -> u64 {
    let width = width as u64;
    if len < width {
        0
    } else {
        (len - width) / align as u64 + 1
    }
}

fn value_at(rs: &RegionSnapshot, addr: u64, ty: ValueType, order: ByteOrder) -> Option<Value> {
    let mut buf = [0u8; 8];
    let bytes = &mut buf[..ty.width()];
    if !rs.read_at(addr, bytes) {
        return None;
    }
    Value::decode(ty, bytes, order)
}

fn check_value(spec: &ScanSpec, v: &Value) -> Result<(), ScanError> {
    if v.value_type() != spec.value_type {
        return Err(ScanError::TypeMismatch {
            expected: spec.value_type,
            found: v.value_type(),
        });
    }
    Ok(())
}

fn check_float_mode(spec: &ScanSpec, float_mode: bool) -> Result<(), ScanError> {
    if float_mode != spec.value_type.is_float() {
        return Err(ScanError::ModeNotForType(spec.value_type));
    }
    Ok(())
}

fn check_bounds(a: f64, b: f64, is_range: bool) -> Result<(), ScanError> {
    let ok = if is_range {
        !a.is_nan() && !b.is_nan() && a <= b
    } else {
        a.is_finite() && b.is_finite() && b >= 0.0
    };
    if ok {
        Ok(())
    } else {
        Err(ScanError::InvalidFloatBounds)
    }
}

fn equals(a: &Value, b: &Value) -> bool {
    match (a.as_i128(), b.as_i128()) {
        (Some(x), Some(y)) => x == y,
        _ => match (a.as_f64(), b.as_f64()) {
            // Numeric float equality: NaN never equals anything.
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
    }
}

fn compare(prev: &Value, cur: &Value) -> Option<std::cmp::Ordering> {
    match (prev.as_i128(), cur.as_i128()) {
        (Some(p), Some(c)) => Some(p.cmp(&c)),
        _ => match (prev.as_f64(), cur.as_f64()) {
            (Some(p), Some(c)) => p.partial_cmp(&c),
            _ => None,
        },
    }
}

fn float_in_range(v: &Value, min: f64, max: f64) -> bool {
    v.as_f64().is_some_and(|x| x >= min && x <= max)
}

fn float_within(v: &Value, target: f64, tolerance: f64) -> bool {
    v.as_f64().is_some_and(|x| (x - target).abs() <= tolerance)
}

fn validate_initial(spec: &ScanSpec, mode: &InitialScan) -> Result<(), ScanError> {
    match mode {
        InitialScan::Exact(v) => check_value(spec, v),
        InitialScan::Unknown => Ok(()),
        InitialScan::FloatRange { min, max } => {
            check_float_mode(spec, true)?;
            check_bounds(*min, *max, true)
        }
        InitialScan::FloatTolerance { target, tolerance } => {
            check_float_mode(spec, true)?;
            check_bounds(*target, *tolerance, false)
        }
        InitialScan::FloatBitwise(v) => {
            check_float_mode(spec, true)?;
            check_value(spec, v)
        }
    }
}

fn validate_narrow(spec: &ScanSpec, mode: &Narrow) -> Result<(), ScanError> {
    match mode {
        Narrow::Exact(v) => check_value(spec, v),
        Narrow::Changed | Narrow::Unchanged | Narrow::Increased | Narrow::Decreased => Ok(()),
        Narrow::IncreasedBy(v) | Narrow::DecreasedBy(v) => {
            check_float_mode(spec, false)?;
            check_value(spec, v)
        }
        Narrow::FloatRange { min, max } => {
            check_float_mode(spec, true)?;
            check_bounds(*min, *max, true)
        }
        Narrow::FloatTolerance { target, tolerance } => {
            check_float_mode(spec, true)?;
            check_bounds(*target, *tolerance, false)
        }
        Narrow::FloatBitwise(v) => {
            check_float_mode(spec, true)?;
            check_value(spec, v)
        }
    }
}

fn initial_matches(mode: &InitialScan, v: &Value) -> bool {
    match mode {
        InitialScan::Exact(t) => equals(v, t),
        InitialScan::Unknown => true,
        InitialScan::FloatRange { min, max } => float_in_range(v, *min, *max),
        InitialScan::FloatTolerance { target, tolerance } => float_within(v, *target, *tolerance),
        InitialScan::FloatBitwise(t) => v.to_bits() == t.to_bits(),
    }
}

fn narrow_matches(mode: &Narrow, prev: &Value, cur: &Value) -> bool {
    use std::cmp::Ordering::{Greater, Less};
    match mode {
        Narrow::Exact(t) => equals(cur, t),
        // Changed/unchanged compare bit patterns, so a float that stays NaN is unchanged.
        Narrow::Changed => prev.to_bits() != cur.to_bits(),
        Narrow::Unchanged => prev.to_bits() == cur.to_bits(),
        Narrow::Increased => compare(prev, cur) == Some(Less),
        Narrow::Decreased => compare(prev, cur) == Some(Greater),
        Narrow::IncreasedBy(n) => match (prev.as_i128(), cur.as_i128(), n.as_i128()) {
            (Some(p), Some(c), Some(n)) => c - p == n,
            _ => false,
        },
        Narrow::DecreasedBy(n) => match (prev.as_i128(), cur.as_i128(), n.as_i128()) {
            (Some(p), Some(c), Some(n)) => p - c == n,
            _ => false,
        },
        Narrow::FloatRange { min, max } => float_in_range(cur, *min, *max),
        Narrow::FloatTolerance { target, tolerance } => float_within(cur, *target, *tolerance),
        Narrow::FloatBitwise(t) => cur.to_bits() == t.to_bits(),
    }
}

/// The first scan of a session: every aligned slot of every region in
/// `snapshot` is tested against `mode`.
pub fn initial_scan(
    snapshot: &Snapshot,
    spec: &ScanSpec,
    mode: &InitialScan,
    limits: &CandidateLimits,
    cancel: &Cancellation,
) -> Result<CandidateSet, ScanError> {
    validate_initial(spec, mode)?;
    let align = spec.effective_alignment();
    if align == 0 {
        return Err(ScanError::InvalidAlignment(align));
    }
    let ty = spec.value_type;
    let mut budget = limits.max_bitmap_bytes;
    let mut regions = Vec::with_capacity(snapshot.regions().len());
    for rs in snapshot.regions() {
        let order = region_order(spec, rs)?;
        let region = rs.region();
        let slots = slots_in(region.len, ty.width(), align);
        let mut builder = RegionBuilder::new(
            region.id,
            region.start,
            slots,
            align as u64,
            &mut budget,
            limits.max_bitmap_bytes,
        )?;
        for slot in 0..slots {
            if slot.is_multiple_of(CANCEL_STRIDE) && cancel.is_cancelled() {
                return Err(ScanError::Cancelled);
            }
            let addr = region.start + slot * align as u64;
            if value_at(rs, addr, ty, order).is_some_and(|v| initial_matches(mode, &v)) {
                builder.set(slot);
            }
        }
        regions.push(builder.finish(limits)?);
    }
    Ok(CandidateSet {
        spec: *spec,
        identity: snapshot.identity().clone(),
        regions,
    })
}

/// Keeps the survivors of `set` for which `mode` holds between `previous`
/// and `current`. Both snapshots must be comparable with each other and
/// with the set's content.
pub fn narrow(
    set: &CandidateSet,
    previous: &Snapshot,
    current: &Snapshot,
    mode: &Narrow,
    limits: &CandidateLimits,
    cancel: &Cancellation,
) -> Result<CandidateSet, ScanError> {
    validate_narrow(&set.spec, mode)?;
    if !previous.is_comparable_with(current) || set.identity != *current.identity() {
        return Err(ScanError::NotComparable);
    }
    let ty = set.spec.value_type;
    let mut budget = limits.max_bitmap_bytes;
    let mut regions = Vec::with_capacity(set.regions.len());
    for rc in &set.regions {
        let (Some(prev_rs), Some(cur_rs)) = (previous.region(rc.region), current.region(rc.region))
        else {
            return Err(ScanError::NotComparable);
        };
        let order = region_order(&set.spec, cur_rs)?;
        let keep = |slot: u64| {
            let addr = rc.start + slot * rc.align;
            match (
                value_at(prev_rs, addr, ty, order),
                value_at(cur_rs, addr, ty, order),
            ) {
                (Some(p), Some(c)) => narrow_matches(mode, &p, &c),
                _ => false,
            }
        };
        regions.push(narrow_region(rc, keep, &mut budget, limits, cancel)?);
    }
    Ok(CandidateSet {
        spec: set.spec,
        identity: set.identity.clone(),
        regions,
    })
}

fn narrow_region(
    rc: &RegionCandidates,
    keep: impl Fn(u64) -> bool,
    budget: &mut u64,
    limits: &CandidateLimits,
    cancel: &Cancellation,
) -> Result<RegionCandidates, ScanError> {
    match &rc.repr {
        Repr::List(list) => {
            let mut out = Vec::new();
            for (i, &slot) in list.iter().enumerate() {
                if (i as u64).is_multiple_of(CANCEL_STRIDE) && cancel.is_cancelled() {
                    return Err(ScanError::Cancelled);
                }
                if keep(slot) {
                    out.push(slot);
                }
            }
            Ok(list_region(rc, out))
        }
        Repr::Bitmap(_) => {
            let mut builder = RegionBuilder::new(
                rc.region,
                rc.start,
                rc.slots,
                rc.align,
                budget,
                limits.max_bitmap_bytes,
            )?;
            for (i, slot) in rc.slots_iter().enumerate() {
                if (i as u64).is_multiple_of(CANCEL_STRIDE) && cancel.is_cancelled() {
                    return Err(ScanError::Cancelled);
                }
                if keep(slot) {
                    builder.set(slot);
                }
            }
            Ok(builder.finish(limits)?)
        }
    }
}
