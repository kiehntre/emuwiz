//! Paused, bounded, chunked memory snapshots.

use std::fmt;

use crate::backend::{BackendError, ContentIdentity, FrameCount, MemoryBackend};
use crate::progress::{Cancellation, ProgressSink};
use crate::read_loop::{ReadError, ReadOptions, read_range};
use crate::region::{Region, RegionId};

/// Default upper bound on the bytes one snapshot may hold.
pub const DEFAULT_SNAPSHOT_LIMIT: u64 = 64 * 1024 * 1024;

/// Snapshot bytes are stored in chunks of this size, so no single allocation
/// grows with the size of emulated memory.
pub const SNAPSHOT_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotOptions {
    pub read: ReadOptions,
    /// Refuse (before reading) if the selected regions exceed this many bytes.
    pub max_total_bytes: u64,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            read: ReadOptions::default(),
            max_total_bytes: DEFAULT_SNAPSHOT_LIMIT,
        }
    }
}

/// The bytes of one region at the moment of the snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionSnapshot {
    region: Region,
    chunks: Vec<Box<[u8]>>,
    /// Addresses where the backend's replies ended short (block boundaries).
    short_reply_ends: Vec<u64>,
    largest_reply: usize,
}

impl RegionSnapshot {
    pub fn region(&self) -> &Region {
        &self.region
    }

    pub fn len(&self) -> u64 {
        self.region.len
    }

    pub fn is_empty(&self) -> bool {
        self.region.len == 0
    }

    pub fn short_reply_ends(&self) -> &[u64] {
        &self.short_reply_ends
    }

    pub fn largest_reply(&self) -> usize {
        self.largest_reply
    }

    /// Copies `out.len()` bytes starting at `addr`. Returns false (and leaves
    /// `out` unspecified) if the range is not inside this region.
    pub fn read_at(&self, addr: u64, out: &mut [u8]) -> bool {
        if !self.region.contains_range(addr, out.len() as u64) {
            return false;
        }
        let mut offset = (addr - self.region.start) as usize;
        let mut written = 0;
        while written < out.len() {
            let chunk = &self.chunks[offset / SNAPSHOT_CHUNK];
            let within = offset % SNAPSHOT_CHUNK;
            let take = (chunk.len() - within).min(out.len() - written);
            out[written..written + take].copy_from_slice(&chunk[within..within + take]);
            written += take;
            offset += take;
        }
        true
    }

    pub fn byte_at(&self, addr: u64) -> Option<u8> {
        let mut b = [0u8; 1];
        self.read_at(addr, &mut b).then_some(b[0])
    }
}

/// A coherent copy of selected regions, taken while the backend was paused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    identity: ContentIdentity,
    regions: Vec<RegionSnapshot>,
    total_bytes: u64,
    frame: Option<FrameCount>,
}

impl Snapshot {
    pub fn identity(&self) -> &ContentIdentity {
        &self.identity
    }

    /// The backend's frame number when the snapshot was taken, if known.
    pub fn frame(&self) -> Option<FrameCount> {
        self.frame
    }

    pub fn regions(&self) -> &[RegionSnapshot] {
        &self.regions
    }

    pub fn region(&self, id: RegionId) -> Option<&RegionSnapshot> {
        self.regions.iter().find(|r| r.region.id == id)
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// True when both snapshots cover the same content and the same regions,
    /// so their bytes may be compared.
    pub fn is_comparable_with(&self, other: &Snapshot) -> bool {
        self.identity == other.identity
            && self.regions.len() == other.regions.len()
            && self
                .regions
                .iter()
                .zip(&other.regions)
                .all(|(a, b)| a.region == b.region)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotError {
    /// The backend was not paused when the snapshot started.
    NotPaused,
    /// The backend was no longer paused when the snapshot finished.
    ResumedDuringSnapshot,
    IdentityChanged {
        expected: ContentIdentity,
        found: ContentIdentity,
    },
    /// No region was selected, or a selected region id does not exist.
    NoRegions,
    UnknownRegion(RegionId),
    TooLarge {
        needed: u64,
        limit: u64,
    },
    Read {
        region: RegionId,
        source: ReadError,
    },
    Backend(BackendError),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPaused => write!(f, "the game must be paused before a snapshot"),
            Self::ResumedDuringSnapshot => {
                write!(f, "the game was resumed while the snapshot was being taken")
            }
            Self::IdentityChanged { expected, found } => write!(
                f,
                "the running content changed (expected {}, found {})",
                expected.content_name, found.content_name
            ),
            Self::NoRegions => write!(f, "no memory regions were selected"),
            Self::UnknownRegion(id) => write!(f, "region {} does not exist", id.0),
            Self::TooLarge { needed, limit } => {
                write!(f, "the snapshot needs {needed} bytes; the limit is {limit}")
            }
            Self::Read { region, source } => write!(f, "region {}: {source}", region.0),
            Self::Backend(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for SnapshotError {}

impl From<BackendError> for SnapshotError {
    fn from(e: BackendError) -> Self {
        Self::Backend(e)
    }
}

/// Takes a snapshot of `selection` (or, if `None`, of every region that is
/// scannable by default).
///
/// Fails unless the backend is paused before and after reading and the
/// content identity matches `expected` both times. The engine never pauses
/// or resumes the backend itself: that is the caller's decision.
pub fn take_snapshot(
    backend: &mut dyn MemoryBackend,
    expected: &ContentIdentity,
    selection: Option<&[RegionId]>,
    options: &SnapshotOptions,
    progress: &dyn ProgressSink,
    cancel: &Cancellation,
) -> Result<Snapshot, SnapshotError> {
    if !backend.is_paused()? {
        return Err(SnapshotError::NotPaused);
    }
    check_identity(backend, expected)?;
    let frame_before = backend.frame_count()?;

    let regions: Vec<Region> = match selection {
        Some(ids) => ids
            .iter()
            .map(|id| {
                backend
                    .regions()
                    .iter()
                    .find(|r| r.id == *id)
                    .cloned()
                    .ok_or(SnapshotError::UnknownRegion(*id))
            })
            .collect::<Result<_, _>>()?,
        None => backend
            .regions()
            .iter()
            .filter(|r| r.is_scannable_by_default())
            .cloned()
            .collect(),
    };
    if regions.is_empty() {
        return Err(SnapshotError::NoRegions);
    }
    let needed = regions
        .iter()
        .try_fold(0u64, |acc, r| acc.checked_add(r.len))
        .unwrap_or(u64::MAX);
    if needed > options.max_total_bytes {
        return Err(SnapshotError::TooLarge {
            needed,
            limit: options.max_total_bytes,
        });
    }

    let mut out = Vec::with_capacity(regions.len());
    for region in regions {
        let read = read_range(
            backend,
            &region,
            region.start,
            region.len,
            &options.read,
            progress,
            cancel,
        )
        .map_err(|source| SnapshotError::Read {
            region: region.id,
            source,
        })?;
        let chunks = read
            .bytes
            .chunks(SNAPSHOT_CHUNK)
            .map(Box::<[u8]>::from)
            .collect();
        out.push(RegionSnapshot {
            region,
            chunks,
            short_reply_ends: read.short_reply_ends,
            largest_reply: read.largest_reply,
        });
    }

    if !backend.is_paused()? {
        return Err(SnapshotError::ResumedDuringSnapshot);
    }
    check_identity(backend, expected)?;
    let frame_after = backend.frame_count()?;
    // A paused backend whose frame counter moved was not really paused.
    if let (Some(before), Some(after)) = (frame_before, frame_after)
        && before != after
    {
        return Err(SnapshotError::ResumedDuringSnapshot);
    }

    Ok(Snapshot {
        identity: expected.clone(),
        regions: out,
        total_bytes: needed,
        // Only a number seen both before and after the read is kept.
        frame: frame_before.and(frame_after),
    })
}

fn check_identity(
    backend: &mut dyn MemoryBackend,
    expected: &ContentIdentity,
) -> Result<(), SnapshotError> {
    let found = backend.identity()?;
    if &found != expected {
        return Err(SnapshotError::IdentityChanged {
            expected: expected.clone(),
            found,
        });
    }
    Ok(())
}
