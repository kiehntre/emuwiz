//! Cheat Finder emulator adapters for the `archivefs-memscan` engine.
//!
//! Phase 1 is read-only: adapters read memory, pause, resume and step
//! frames. Nothing here writes emulator memory, loads or saves a state, or
//! changes a user setting. Results are stage 1 ("address found, not tested").

pub mod retroarch_stdin;
