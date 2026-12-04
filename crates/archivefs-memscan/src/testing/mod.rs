//! Test support: a scripted fake backend, a structure-only trace replay
//! backend, and the contract every backend must pass.
//!
//! Public so that adapters in other crates run the same contract. No I/O.
//! Replay traces carry structure only (addresses, reply lengths, block
//! boundaries, timing); every byte value they serve is synthetic.

mod contract;
mod fake;
mod replay;

pub use contract::{ContractCheck, ContractReport, run_contract};
pub use fake::{BankWindow, FakeBackend, Fault, FrameCounter};
pub use replay::{ReplayBackend, Trace, TraceCounter, TraceError, synthetic_byte};
