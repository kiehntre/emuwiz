//! Read-only Cheat Finder backend over RetroArch's stdin command channel.
//!
//! Tier A (transport and process control). Pieces:
//! - [`protocol`]: strict parsing of RetroArch 1.21.0's reply formats.
//! - [`link`]: the request/reply channel; stdout is drained continuously.
//! - [`backend`]: the [`MemoryBackend`](archivefs_memscan::MemoryBackend) implementation:
//!   discovery, exact-length reads, pause, counted and checked frame steps.
//! - [`child`]: the finder's own RetroArch child and its local safe stop
//!   (QUIT, then one SIGTERM to this child only).
//! - [`session`]: scratch config, exact environment, start and stop.
//!
//! No UDP or network port is used; no memory is written; no save state is
//! saved or loaded.

pub mod backend;
pub mod child;
pub mod link;
pub mod protocol;
pub mod session;

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

pub use backend::{
    DiscoveryPlan, FrameWitness, RetroArchStdinBackend, StdinOptions, StepVerdict, TRUST_AFTER,
    UnverifiedReason, WitnessSearch, WitnessSource, WitnessState,
};
pub use child::{FORCE_CLOSED_NOTICE, FinderChild, QUIT_WAIT, StopOutcome, TERM_WAIT};
pub use session::{FinderEnvironment, FinderLaunch, FinderSession, FinderStartError};
