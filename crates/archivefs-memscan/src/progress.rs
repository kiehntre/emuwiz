//! Progress reporting and cancellation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::region::RegionId;

/// Progress through one region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub region: RegionId,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

pub trait ProgressSink {
    fn report(&self, progress: &Progress);
}

impl<F: Fn(&Progress)> ProgressSink for F {
    fn report(&self, progress: &Progress) {
        self(progress);
    }
}

/// Discards progress.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn report(&self, _progress: &Progress) {}
}

/// A shared cancellation flag, checked between backend requests and between
/// scan steps.
#[derive(Debug, Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}
