//! What the Cheat Finder workshop ([`super::workshop`]) needs from a live
//! session: reading memory, the session's own checked writes, its held
//! values and its scratch savestate. The workshop talks to this trait, so
//! every emulator's session goes through the same workshop and the same
//! write safeguards.

use std::time::Duration;

use archivefs_memscan::MemoryBackend;

use super::retroarch_stdin::session::Held;
use super::state_op::{SlotFile, StateFailure};
use super::write::{ActiveEntry, Order, Refusal, SessionState, Value, WriteRequest};
use super::write_op::WriteOutcome;

/// A live session as the workshop uses it.
pub trait WorkSession {
    /// The session's memory backend. The workshop only reads memory through
    /// it and asks whether the game is paused, pauses and resumes it; it
    /// never writes through it.
    fn memory(&mut self) -> &mut dyn MemoryBackend;

    /// The running core's fingerprint (SHA-256, lowercase hex) as recorded
    /// when the session started, kept with a saved cheat; `None` when it
    /// could not be recorded.
    fn running_identity(&self) -> Option<String>;

    /// Binds this session's writes, once, before any write (read only). The
    /// binding is kept inside the session; no caller can supply or change
    /// it. Any failure closes the session's write lock for good.
    /// `finder_session` is the finder's own session id (the scratch folder
    /// name).
    fn write_binding(&mut self, finder_session: &str, profile_id: &str) -> Result<(), String>;

    /// One write through the one protected write operation, with everything
    /// that binds it taken from the session itself (its binding, its own
    /// write lock, which a failure closes for the rest of the session).
    /// Refused without a binding. The caller gives only the request and
    /// what only it can know: the session state, the byte order, the active
    /// entries and whether it confirmed the pause. A freeze tick is refused
    /// here: only [`Self::freeze_tick`] writes one.
    fn write_once(
        &mut self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        active: &[ActiveEntry],
        pause_confirmed: bool,
        timeout: Duration,
    ) -> WriteOutcome;

    /// A session that has not yet seen a checked change arrive.
    /// [`Self::hold`] refuses until one has; a caller freezing a value sets
    /// it once first.
    fn needs_first_write(&self) -> bool;

    /// Start holding a value (written by the next [`Self::freeze_tick`]).
    /// Only while writing is bound and the lock is open, within the
    /// session's own limits. Sends nothing.
    fn hold(&mut self, address: u32, value: Value) -> Result<(), Refusal>;

    /// Stop holding one value. No batch is in flight once this returns:
    /// nothing is written for it again.
    fn release(&mut self, address: u32) -> Option<Held>;

    /// Stop holding everything (Stop, close, a failure); how many there
    /// were.
    fn release_all(&mut self) -> usize;

    /// One freeze tick. For each held entry in turn, one full protected
    /// write, never two at once; the game may be running (best effort).
    /// Anything but a clean write releases every held value and ends the
    /// tick: a failure has also closed the write lock. `byte_order`: the
    /// machine's own (the workshop's).
    fn freeze_tick(
        &mut self,
        timeout: Duration,
        byte_order: Option<Order>,
    ) -> Vec<(Held, WriteOutcome)>;

    /// Save a scratch savestate. Only while writing is bound and the lock
    /// is open, with nothing held. A serious failure closes the lock.
    fn save_state(&mut self, timeout: Duration) -> Result<SlotFile, StateFailure>;

    /// Load the slot and confirm it by the verification set. Allowed while
    /// the lock is open, or once more after an unconfirmed restore
    /// (`retry`); anything not confirmed closes the lock for good.
    fn load_state(
        &mut self,
        set: &[(u32, u8)],
        retry: bool,
        timeout: Duration,
    ) -> Result<(), StateFailure>;

    /// Close writing for the rest of the session (after a state load).
    fn close_writes(&mut self, reason: &str);

    /// True when memory is held still by a memory capture while the game
    /// keeps running (standalone PCSX2), not by pausing the game. Words
    /// shown to people must then say "capture", never "paused".
    fn holds_still_by_capture(&self) -> bool {
        false
    }
}
