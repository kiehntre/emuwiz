//! Deterministic candidate ranking. Fixed rules only; no model of any kind.

use crate::candidates::{Candidate, CandidateSet};
use crate::region::{BankIdentity, ByteOrder, MemoryKind};
use crate::snapshot::Snapshot;
use crate::value::Value;

/// What the user told the wizard about the value, if anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RankHints {
    /// Inclusive range the on-screen value is expected to lie in (for example
    /// lives `0..=99`). Integers only.
    pub plausible_range: Option<(i128, i128)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RankReason {
    InPlausibleRange,
    OutsidePlausibleRange,
    InRam,
    InRom,
    BankUnknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankedCandidate {
    pub candidate: Candidate,
    /// The value in the snapshot used for ranking, if it could be decoded.
    pub value: Option<Value>,
    pub score: i32,
    pub reasons: Vec<RankReason>,
}

/// Ranks at most `max` survivors by fixed rules, highest score first, ties by
/// ascending address. The same inputs always give the same order.
pub fn rank(
    set: &CandidateSet,
    current: &Snapshot,
    hints: &RankHints,
    max: usize,
) -> Vec<RankedCandidate> {
    let ty = set.spec().value_type;
    let mut out: Vec<RankedCandidate> = set
        .iter()
        .map(|candidate| {
            let mut score = 0;
            let mut reasons = Vec::new();
            let rs = current.region(candidate.region);
            let value = rs.and_then(|rs| {
                let order = set
                    .spec()
                    .byte_order
                    .unwrap_or(rs.region().byte_order.value);
                let order = if ty.width() == 1 {
                    ByteOrder::Little
                } else {
                    order
                };
                let mut buf = [0u8; 8];
                let bytes = &mut buf[..ty.width()];
                rs.read_at(candidate.address, bytes)
                    .then(|| Value::decode(ty, bytes, order))
                    .flatten()
            });
            if let (Some((lo, hi)), Some(v)) =
                (hints.plausible_range, value.and_then(|v| v.as_i128()))
            {
                if (lo..=hi).contains(&v) {
                    score += 2;
                    reasons.push(RankReason::InPlausibleRange);
                } else {
                    score -= 2;
                    reasons.push(RankReason::OutsidePlausibleRange);
                }
            }
            if let Some(rs) = rs {
                let region = rs.region();
                match region.kind.value {
                    MemoryKind::Ram => {
                        score += 1;
                        reasons.push(RankReason::InRam);
                    }
                    MemoryKind::Rom => {
                        score -= 3;
                        reasons.push(RankReason::InRom);
                    }
                    MemoryKind::Mmio | MemoryKind::Unknown => {}
                }
                if !matches!(region.bank.value, BankIdentity::Fixed) {
                    score -= 1;
                    reasons.push(RankReason::BankUnknown);
                }
            }
            RankedCandidate {
                candidate,
                value,
                score,
                reasons,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(a.candidate.address.cmp(&b.candidate.address))
            .then(a.candidate.region.cmp(&b.candidate.region))
    });
    out.truncate(max);
    out
}
