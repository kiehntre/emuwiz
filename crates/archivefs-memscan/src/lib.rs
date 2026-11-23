//! Emulator-agnostic, read-only memory snapshot and scan engine (Cheat Finder, Phase 1).
//!
//! This crate knows nothing about emulators and performs no I/O. A backend
//! (an emulator adapter, implemented elsewhere) exposes memory through the
//! [`MemoryBackend`] trait; this crate reads it, takes paused snapshots, and
//! narrows candidate addresses with deterministic scans.
//!
//! Rules this crate enforces (see the Phase 1 design note, rev 2):
//!
//! - **Read-only.** The trait has no write, freeze or state-load method.
//! - **Snapshots need a paused backend.** [`take_snapshot`] fails unless the
//!   backend reports paused before and after the read, and the content
//!   identity is unchanged.
//! - **No fixed chunk size.** [`read_range`] continues from
//!   `address + bytes returned`, verifies the echoed address and the reply
//!   length on every read, and never guesses missing bytes.
//! - **Nothing is assumed about memory.** Every [`Region`] attribute carries a
//!   [`Provenance`]; what a backend does not report is `Unknown`.
//! - **Deterministic only.** Scans and [`rank`] use fixed rules; there is no
//!   model or heuristic service in the scan path.
//! - **A result is an address, not a cheat.** Everything here produces stage 1
//!   ("address discovered") results at most; see [`ResultStage`].

#![forbid(unsafe_code)]

mod backend;
mod candidates;
mod capability;
mod differential;
mod progress;
mod rank;
mod read_loop;
mod region;
mod scan;
mod snapshot;
mod stage;
mod value;

pub mod testing;

pub use backend::{
    BackendError, BackendReport, ContentIdentity, FrameBasis, FrameCount, MemoryBackend, ReadReply,
};
pub use candidates::{Candidate, CandidateError, CandidateLimits, CandidateSet};
pub use capability::{Capabilities, CapabilityStatus};
pub use differential::{
    AabResult, AabSnapshots, DifferentialError, FrameIntervals, IntervalEvidence, differential,
};
pub use progress::{Cancellation, NoProgress, Progress, ProgressSink};
pub use rank::{RankHints, RankReason, RankedCandidate, rank};
pub use read_loop::{
    REQUEST_CAP_STDIN, REQUEST_CAP_UDP, RangeRead, ReadError, ReadOptions, read_range,
};
pub use region::{
    Attr, BankIdentity, ByteOrder, Exportability, MemoryDomain, MemoryKind, Provenance, Region,
    RegionId, Writability,
};
pub use scan::{InitialScan, Narrow, ScanError, ScanSpec, initial_scan, narrow};
pub use snapshot::{
    DEFAULT_SNAPSHOT_LIMIT, RegionSnapshot, SNAPSHOT_CHUNK, Snapshot, SnapshotError,
    SnapshotOptions, take_snapshot,
};
pub use stage::ResultStage;
pub use value::{Value, ValueType};
