//! Compact survivor sets: a bitmap while dense, a sorted list once small.

use std::fmt;

use crate::backend::ContentIdentity;
use crate::region::RegionId;
use crate::scan::ScanSpec;

/// Bounds on candidate storage. Exceeding a bound is an error, never a silent
/// truncation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateLimits {
    /// Total bytes of bitmap storage allowed across all regions.
    pub max_bitmap_bytes: u64,
    /// Most entries allowed in list form.
    pub max_list_len: usize,
    /// A region switches from bitmap to list once its survivors are at most this.
    pub list_threshold: usize,
}

impl Default for CandidateLimits {
    fn default() -> Self {
        Self {
            max_bitmap_bytes: 64 * 1024 * 1024,
            max_list_len: 4 * 1024 * 1024,
            list_threshold: 1 << 16,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateError {
    Overflow { needed: u64, limit: u64 },
}

impl fmt::Display for CandidateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Overflow { needed, limit } => write!(
                f,
                "too many candidates to keep ({needed} needed, limit {limit}); narrow the regions or the value type"
            ),
        }
    }
}

impl std::error::Error for CandidateError {}

/// One surviving address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Candidate {
    pub region: RegionId,
    pub address: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Repr {
    /// Bit `i` set means slot `i` (address `start + i * align`) survives.
    Bitmap(Vec<u64>),
    /// Sorted, unique slot indices.
    List(Vec<u64>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegionCandidates {
    pub(crate) region: RegionId,
    pub(crate) start: u64,
    pub(crate) slots: u64,
    pub(crate) align: u64,
    pub(crate) repr: Repr,
    pub(crate) count: u64,
}

impl RegionCandidates {
    fn address(&self, slot: u64) -> u64 {
        self.start + slot * self.align
    }

    pub(crate) fn slots_iter(&self) -> Box<dyn Iterator<Item = u64> + '_> {
        match &self.repr {
            Repr::List(list) => Box::new(list.iter().copied()),
            Repr::Bitmap(words) => Box::new(words.iter().enumerate().flat_map(|(w, &bits)| {
                let base = w as u64 * 64;
                (0..64u64)
                    .filter(move |b| bits & (1 << b) != 0)
                    .map(move |b| base + b)
            })),
        }
    }
}

/// The addresses that survived every scan so far, for one value type,
/// byte-order choice and alignment. Narrowing returns a new set, so keeping
/// the previous one is a free undo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateSet {
    pub(crate) spec: ScanSpec,
    pub(crate) identity: ContentIdentity,
    pub(crate) regions: Vec<RegionCandidates>,
}

impl CandidateSet {
    pub fn spec(&self) -> &ScanSpec {
        &self.spec
    }

    pub fn identity(&self) -> &ContentIdentity {
        &self.identity
    }

    pub fn len(&self) -> u64 {
        self.regions.iter().map(|r| r.count).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Survivors per region, in region order.
    pub fn counts(&self) -> Vec<(RegionId, u64)> {
        self.regions.iter().map(|r| (r.region, r.count)).collect()
    }

    /// Every survivor, in region order then ascending address.
    pub fn iter(&self) -> impl Iterator<Item = Candidate> + '_ {
        self.regions.iter().flat_map(|r| {
            r.slots_iter().map(move |slot| Candidate {
                region: r.region,
                address: r.address(slot),
            })
        })
    }
}

/// Collects matches for one region, then picks the compact form.
pub(crate) struct RegionBuilder {
    region: RegionId,
    start: u64,
    slots: u64,
    align: u64,
    words: Vec<u64>,
    count: u64,
}

impl RegionBuilder {
    /// `budget` is the remaining bitmap allowance in bytes; it is reduced here.
    pub(crate) fn new(
        region: RegionId,
        start: u64,
        slots: u64,
        align: u64,
        budget: &mut u64,
        limit: u64,
    ) -> Result<Self, CandidateError> {
        let words = slots.div_ceil(64);
        let bytes = words.saturating_mul(8);
        if bytes > *budget {
            return Err(CandidateError::Overflow {
                needed: bytes,
                limit,
            });
        }
        *budget -= bytes;
        let len = usize::try_from(words).map_err(|_| CandidateError::Overflow {
            needed: bytes,
            limit,
        })?;
        Ok(Self {
            region,
            start,
            slots,
            align,
            words: vec![0; len],
            count: 0,
        })
    }

    pub(crate) fn set(&mut self, slot: u64) {
        let (w, b) = ((slot / 64) as usize, slot % 64);
        if self.words[w] & (1 << b) == 0 {
            self.words[w] |= 1 << b;
            self.count += 1;
        }
    }

    pub(crate) fn finish(
        self,
        limits: &CandidateLimits,
    ) -> Result<RegionCandidates, CandidateError> {
        let as_bitmap = RegionCandidates {
            region: self.region,
            start: self.start,
            slots: self.slots,
            align: self.align,
            repr: Repr::Bitmap(self.words),
            count: self.count,
        };
        if self.count > limits.list_threshold as u64 {
            return Ok(as_bitmap);
        }
        if self.count > limits.max_list_len as u64 {
            return Err(CandidateError::Overflow {
                needed: self.count,
                limit: limits.max_list_len as u64,
            });
        }
        let list: Vec<u64> = as_bitmap.slots_iter().collect();
        Ok(RegionCandidates {
            repr: Repr::List(list),
            ..as_bitmap
        })
    }
}

/// Builds a list-form region directly (used when narrowing a list).
pub(crate) fn list_region(template: &RegionCandidates, survivors: Vec<u64>) -> RegionCandidates {
    RegionCandidates {
        region: template.region,
        start: template.start,
        slots: template.slots,
        align: template.align,
        count: survivors.len() as u64,
        repr: Repr::List(survivors),
    }
}
