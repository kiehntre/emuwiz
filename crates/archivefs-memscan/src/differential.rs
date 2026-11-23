//! A/A/B differential: remove noise first, then keep what the action changed.

use std::fmt;

use crate::candidates::{CandidateLimits, CandidateSet};
use crate::progress::Cancellation;
use crate::scan::{InitialScan, Narrow, ScanError, ScanSpec, initial_scan, narrow};
use crate::snapshot::Snapshot;

/// Frames elapsed between the snapshots, as stated by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameIntervals {
    pub a1_to_a2: u64,
    pub a2_to_b: u64,
}

/// The three snapshots of one A/A/B pass, and the caller's statement of the
/// frames between them (required when the snapshots carry no frame counts).
#[derive(Debug, Clone, Copy)]
pub struct AabSnapshots<'a> {
    pub a1: &'a Snapshot,
    pub a2: &'a Snapshot,
    pub b: &'a Snapshot,
    pub stated: Option<FrameIntervals>,
}

/// How far the frame intervals can be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntervalEvidence {
    /// All three snapshots carry frame numbers that the emulator reported,
    /// or that the adapter counted and an in-game counter confirmed.
    Verified,
    /// Stated by the caller, or counted by the adapter without confirmation.
    /// The engine checked only that the two intervals are equal.
    StatedUnverified,
}

impl IntervalEvidence {
    /// Results built on unverified intervals carry lower confidence and must
    /// show [`Self::label`]. The differential still runs on them.
    pub const fn is_lower_confidence(self) -> bool {
        matches!(self, Self::StatedUnverified)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::StatedUnverified => "stated, unverified",
        }
    }
}

/// The result of one A/A/B pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AabResult {
    pub candidates: CandidateSet,
    /// Slots that changed between A1 and A2 with no user action: noise, excluded.
    pub noise_excluded: u64,
    /// Slots that survived the noise filter, before the action test.
    pub after_noise: u64,
    /// The interval used for both steps, in frames.
    pub frames_per_interval: u64,
    pub interval_evidence: IntervalEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DifferentialError {
    /// Not every snapshot has a frame count and the caller stated no intervals.
    FrameIntervalsUnknown,
    /// The snapshots' frame counts go backwards.
    FramesOutOfOrder {
        a1: u64,
        a2: u64,
        b: u64,
    },
    /// The caller's stated intervals do not match the snapshots' frame counts.
    StatedIntervalsDisagree {
        measured: FrameIntervals,
        stated: FrameIntervals,
    },
    /// A1 to A2 and A2 to B must span the same number of frames.
    FrameIntervalMismatch(FrameIntervals),
    /// A zero interval gives no noise baseline.
    FrameIntervalZero,
    Scan(ScanError),
}

impl fmt::Display for DifferentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameIntervalsUnknown => write!(
                f,
                "the frames between snapshots are not known; state them or use a backend that reports frames"
            ),
            Self::FramesOutOfOrder { a1, a2, b } => {
                write!(f, "snapshot frames go backwards ({a1}, {a2}, {b})")
            }
            Self::StatedIntervalsDisagree { measured, stated } => write!(
                f,
                "stated intervals {}/{} disagree with measured {}/{}",
                stated.a1_to_a2, stated.a2_to_b, measured.a1_to_a2, measured.a2_to_b
            ),
            Self::FrameIntervalMismatch(i) => write!(
                f,
                "A1 to A2 spans {} frames but A2 to B spans {}; they must be equal",
                i.a1_to_a2, i.a2_to_b
            ),
            Self::FrameIntervalZero => write!(f, "the frame interval must be at least 1"),
            Self::Scan(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for DifferentialError {}

impl From<ScanError> for DifferentialError {
    fn from(e: ScanError) -> Self {
        Self::Scan(e)
    }
}

fn resolve_intervals(
    a1: &Snapshot,
    a2: &Snapshot,
    b: &Snapshot,
    stated: Option<FrameIntervals>,
) -> Result<(u64, IntervalEvidence), DifferentialError> {
    let frames = (a1.frame(), a2.frame(), b.frame());
    let counted_verified = match frames {
        (Some(x), Some(y), Some(z)) => {
            x.basis.is_verified() && y.basis.is_verified() && z.basis.is_verified()
        }
        _ => false,
    };
    // Numbers from different epochs are not comparable: treat as unknown.
    let same_epoch =
        matches!(frames, (Some(x), Some(y), Some(z)) if x.epoch == y.epoch && y.epoch == z.epoch);
    let frames = if same_epoch {
        frames
    } else {
        (None, None, None)
    };
    let measured = match (
        frames.0.map(|f| f.value),
        frames.1.map(|f| f.value),
        frames.2.map(|f| f.value),
    ) {
        (Some(f1), Some(f2), Some(fb)) => {
            if f2 < f1 || fb < f2 {
                return Err(DifferentialError::FramesOutOfOrder {
                    a1: f1,
                    a2: f2,
                    b: fb,
                });
            }
            Some(FrameIntervals {
                a1_to_a2: f2 - f1,
                a2_to_b: fb - f2,
            })
        }
        _ => None,
    };
    let evidence = if measured.is_some() && counted_verified {
        IntervalEvidence::Verified
    } else {
        IntervalEvidence::StatedUnverified
    };
    let intervals = match (measured, stated) {
        (Some(m), Some(s)) if m != s => {
            return Err(DifferentialError::StatedIntervalsDisagree {
                measured: m,
                stated: s,
            });
        }
        (Some(m), _) => m,
        (None, Some(s)) => s,
        (None, None) => return Err(DifferentialError::FrameIntervalsUnknown),
    };
    if intervals.a1_to_a2 != intervals.a2_to_b {
        return Err(DifferentialError::FrameIntervalMismatch(intervals));
    }
    if intervals.a1_to_a2 == 0 {
        return Err(DifferentialError::FrameIntervalZero);
    }
    Ok((intervals.a1_to_a2, evidence))
}

/// A/A/B differential.
///
/// `snapshots.a1` and `snapshots.a2` are taken with no user action between them; `b` after the
/// action (`snapshots.b`). Survivors are slots unchanged from A1 to A2 for which `action`
/// holds from A2 to B. Confirm with a repeated B by calling [`narrow`] again
/// on the result.
///
/// **Equal frame intervals are required.** A1 to A2 and A2 to B must span the
/// same number of frames, so that memory which changes with time (timers,
/// counters) changes by the same amount in both intervals and the noise
/// baseline is valid. The intervals come from the snapshots' frame counts
/// when the backend reports them; otherwise the caller must state them in
/// `snapshots.stated`. If both exist they must agree. Mismatched, zero, unknown or
/// backwards intervals are refused. The result says whether the interval is
/// [`IntervalEvidence::Verified`] or only "stated, unverified".
///
/// Phase 1 takes A1 and A2 without reloading a state.
pub fn differential(
    snapshots: AabSnapshots<'_>,
    spec: &ScanSpec,
    action: &Narrow,
    limits: &CandidateLimits,
    cancel: &Cancellation,
) -> Result<AabResult, DifferentialError> {
    let AabSnapshots { a1, a2, b, stated } = snapshots;
    let (frames_per_interval, interval_evidence) = resolve_intervals(a1, a2, b, stated)?;
    let all = initial_scan(a1, spec, &InitialScan::Unknown, limits, cancel)?;
    let quiet = narrow(&all, a1, a2, &Narrow::Unchanged, limits, cancel)?;
    let after_noise = quiet.len();
    let candidates = narrow(&quiet, a2, b, action, limits, cancel)?;
    Ok(AabResult {
        noise_excluded: all.len() - after_noise,
        after_noise,
        frames_per_interval,
        interval_evidence,
        candidates,
    })
}
