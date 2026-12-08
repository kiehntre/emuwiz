//! Changing and holding values in a standalone PCSX2 session: the
//! [`WorkSession`] the Cheat Finder workshop uses, over PINE.
//!
//! The same rules as a RetroArch session's writes, judged here because the
//! transport is not RetroArch's:
//!
//! - **Bound first.** Nothing is written until [`write_binding`] has
//!   passed: the profile is the PCSX2 one and may write, the emulator is
//!   the exact tested deployment, and PCSX2 names the session's game.
//! - **One lock.** Any reply that is not exactly as expected closes
//!   writing for the rest of the session; it is never reopened.
//! - **Only the game's own memory.** A change must lie wholly inside the
//!   profile's write allowlist (the game's part of main memory, never the
//!   console's kernel area), be no wider than the profile allows, and be
//!   little-endian.
//! - **Checked before, read back after.** Before every write PCSX2 must
//!   still name the same game. The bytes there before, the write and the
//!   read-back travel in one message, which PCSX2 runs together.
//! - **Held values** are written only by the session's own tick, at most
//!   four, none overlapping, and only after one change was seen to arrive.
//!
//! The game is running throughout: PCSX2 cannot be paused from outside.
//! [`WorkSession::holds_still_by_capture`] is true, so nothing shown to a
//! person says "paused".
//!
//! [`write_binding`]: WorkSession::write_binding

use std::io::{Read, Write};
use std::time::Duration;

use archivefs_memscan::{
    BackendError, BackendReport, Capabilities, ContentIdentity, FrameCount, MemoryBackend,
    ReadReply, Region,
};

use super::backend::PineBackend;
use crate::cheat_finder::retroarch_stdin::session::Held;
use crate::cheat_finder::state_op::{SlotFile, StateFailure};
use crate::cheat_finder::work_session::WorkSession;
use crate::cheat_finder::write::{
    ActiveEntry, BatchOk, Canary, Evidence, Order, Refusal, SeriousFailure, SessionIdentity,
    SessionState, Span, Value, WriteKind, WriteLock, WriteRequest, may_hold, profile_max_width,
    profile_may_write, write_allowlist,
};
use crate::cheat_finder::write_op::WriteOutcome;

/// The one profile a PCSX2 session writes under.
pub const PROFILE_ID: &str = crate::cheat_finder::profiles::PCSX2_PROFILE_ID;

struct Bound {
    session: String,
}

/// The running game's memory as the workshop sees it: always live, never
/// the search's held capture, and truthfully not paused. The search's own
/// view (captures) is [`PineWork`]'s [`MemoryBackend`].
pub struct LiveMemory<S>(PineBackend<S>);

impl<S: Read + Write> MemoryBackend for LiveMemory<S> {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        self.0.probe()
    }
    fn regions(&self) -> &[Region] {
        self.0.regions()
    }
    fn capabilities(&self) -> &Capabilities {
        self.0.capabilities()
    }
    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        self.0.identity()
    }
    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        self.0.read_live(addr, max_len)
    }
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        Ok(None)
    }
    fn is_paused(&mut self) -> Result<bool, BackendError> {
        Ok(false)
    }
    fn pause(&mut self) -> Result<(), BackendError> {
        Err(BackendError::Refused(
            "PCSX2 cannot be paused from outside".into(),
        ))
    }
    fn resume(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    fn frame_advance(&mut self) -> Result<(), BackendError> {
        self.0.frame_advance()
    }
}

pub struct PineWork<S> {
    backend: LiveMemory<S>,
    /// The Flatpak deployment this session started (64 hex digits).
    deployment: String,
    /// This exact deployment has been checked for changing values.
    verified: bool,
    bound: Option<Bound>,
    lock: WriteLock,
    held: Vec<Held>,
    /// A checked change has been seen to arrive in this session.
    proved: bool,
}

impl<S: Read + Write> PineWork<S> {
    pub fn new(backend: PineBackend<S>, deployment: String, verified: bool) -> Self {
        Self {
            backend: LiveMemory(backend),
            deployment,
            verified,
            bound: None,
            lock: WriteLock::Open,
            held: Vec::new(),
            proved: false,
        }
    }

    /// The compatibility check for a PCSX2 build: everything a session
    /// relies on, tried once in a session of its own. PCSX2 names its game;
    /// a memory capture arrives and is whole; live memory can be read; one
    /// byte can be changed, read back changed in the same exchange, and put
    /// back. Only for a fresh, disposable session: it changes game memory.
    pub fn self_check(&mut self) -> Result<(), String> {
        let text = |e: BackendError| format!("{e:?}");
        let backend = &mut self.backend.0;
        backend.same_game().map_err(text)?;
        backend
            .pause()
            .map_err(|e| format!("memory capture: {}", text(e)))?;
        backend.resume().map_err(text)?;
        // A byte the game leaves alone for a moment, so that what is read
        // back is this check's own change.
        let spots = (0..64u32).map(|n| 0x0010_0000 + n * 0x0007_3210);
        for address in spots {
            let read = |backend: &mut PineBackend<S>| {
                backend
                    .read_live(u64::from(address), 1)
                    .map(|reply| reply.bytes.first().copied())
                    .map_err(text)
            };
            let Some(first) = read(backend)? else {
                continue;
            };
            std::thread::sleep(std::time::Duration::from_millis(100));
            if read(backend)? != Some(first) {
                continue;
            }
            let (before, arrived) = backend
                .pine()
                .write_with_before(address, &[!first])
                .map_err(text)?;
            let (changed, restored) = backend
                .pine()
                .write_with_before(address, &before)
                .map_err(text)?;
            return if arrived && restored && before == [first] && changed == [!first] {
                Ok(())
            } else {
                Err("a changed value did not read back as written".into())
            };
        }
        Err("no still place in memory was found to try a change on".into())
    }

    pub fn backend(&mut self) -> &mut PineBackend<S> {
        &mut self.backend.0
    }

    pub fn held(&self) -> &[Held] {
        &self.held
    }

    fn refuse(why: impl Into<String>) -> WriteOutcome {
        WriteOutcome::Refused(Refusal(why.into()))
    }

    /// Everything that can be judged without touching PCSX2.
    fn judge(
        &self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        others: &[ActiveEntry],
    ) -> Result<(), String> {
        let Some(bound) = &self.bound else {
            return Err("writing has not been bound to this game and machine".into());
        };
        if request.session != bound.session {
            return Err("this change belongs to another session".into());
        }
        if let WriteLock::Closed { reason } = &self.lock {
            return Err(format!("writes are off for this session: {reason}"));
        }
        match (state, request.kind) {
            (SessionState::Active, _) | (SessionState::Restoring, WriteKind::Restore) => {}
            (SessionState::Restoring, _) => {
                return Err("only original values are being put back now".into());
            }
            _ => return Err("the session is stopping; nothing new is written".into()),
        }
        let width = request.value.width();
        if width > profile_max_width(PROFILE_ID) {
            return Err("this value is wider than can be changed here".into());
        }
        let little = !matches!(
            request.value,
            Value::U16 {
                order: Order::Big,
                ..
            } | Value::U32 {
                order: Order::Big,
                ..
            }
        );
        if width > 1 && (byte_order != Some(Order::Little) || !little) {
            return Err("PlayStation 2 values are little-endian".into());
        }
        let span = Span::of(request.address, width);
        if !write_allowlist(PROFILE_ID)
            .iter()
            .any(|allowed| allowed.start <= span.start && span.end <= allowed.end)
        {
            return Err("this address is outside the memory a game may be changed in".into());
        }
        if others.iter().any(|e| e.span.overlaps(&span)) {
            return Err("this overlaps another value that is being changed".into());
        }
        Ok(())
    }

    fn evidence(&self, request: &WriteRequest, reason: &str, replies: String) -> Box<Evidence> {
        let game = self.backend.0.game();
        Box::new(Evidence {
            session: request.session.clone(),
            identity: SessionIdentity {
                session: request.session.clone(),
                system: "PlayStation 2 (standalone PCSX2)".into(),
                basename: game.serial.clone(),
                crc32: u32::from_str_radix(&game.crc, 16).unwrap_or(0),
            },
            profile_id: PROFILE_ID.into(),
            request: request.clone(),
            command_text: format!(
                "PINE: read, write and read back {} byte(s) at {:#x} in one message",
                request.value.width(),
                request.address
            ),
            replies,
            canary: Canary {
                address: 0,
                bytes: Vec::new(),
            },
            reason: reason.into(),
        })
    }

    /// The one place a byte is sent. `others`: every other held place.
    fn write_inner(
        &mut self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        others: &[ActiveEntry],
    ) -> WriteOutcome {
        if let Err(why) = self.judge(request, state, byte_order, others) {
            return Self::refuse(why);
        }
        // Read only: PCSX2 must still name this session's game.
        if let Err(e) = self.backend.0.same_game() {
            let reason = "PCSX2 no longer names this session's game".to_string();
            self.lock.close(&reason);
            self.held.clear();
            return WriteOutcome::NotVerified {
                reason,
                replies: vec![format!("{e:?}")],
            };
        }
        let bytes = request.value.bytes();
        let fail = |this: &mut Self, reason: String, replies: String| {
            this.lock.close(&reason);
            this.held.clear();
            WriteOutcome::Failed {
                evidence: this.evidence(request, &reason, replies),
                failure: SeriousFailure { reason },
            }
        };
        match self
            .backend
            .0
            .pine()
            .write_with_before(request.address, &bytes)
        {
            Ok((before, true)) => {
                if request.kind == WriteKind::SetOnce {
                    self.proved = true;
                }
                WriteOutcome::Written(BatchOk {
                    before,
                    paused: false,
                })
            }
            Ok((before, false)) => fail(
                self,
                "the value read back was not the value written".into(),
                format!("before: {before:02x?}; wanted: {bytes:02x?}"),
            ),
            Err(e) => fail(
                self,
                "PCSX2 did not answer the change as expected".into(),
                format!("{e:?}"),
            ),
        }
    }

    fn spans(&self, except: Option<u32>) -> Vec<ActiveEntry> {
        self.held
            .iter()
            .filter(|h| Some(h.address) != except)
            .map(|h| ActiveEntry {
                span: Span::of(h.address, h.value.width()),
            })
            .collect()
    }
}

impl<S: Read + Write> WorkSession for PineWork<S> {
    fn memory(&mut self) -> &mut dyn MemoryBackend {
        &mut self.backend
    }

    /// The emulator build a cheat was found on: the Flatpak deployment.
    fn running_identity(&self) -> Option<String> {
        Some(self.deployment.clone())
    }

    fn write_binding(&mut self, finder_session: &str, profile_id: &str) -> Result<(), String> {
        let result = (|| {
            if profile_id != PROFILE_ID || !profile_may_write(profile_id) {
                return Err("changing values is not available for this machine".to_string());
            }
            if !self.verified {
                return Err(
                    "this version of PCSX2 has not been checked for changing values yet"
                        .to_string(),
                );
            }
            if finder_session.is_empty() {
                return Err("the session has no name".to_string());
            }
            self.backend
                .0
                .same_game()
                .map_err(|_| "PCSX2 does not name this session's game".to_string())
        })();
        match result {
            Ok(()) => {
                self.bound = Some(Bound {
                    session: finder_session.into(),
                });
                Ok(())
            }
            Err(why) => {
                self.lock.close(&why);
                Err(why)
            }
        }
    }

    fn write_once(
        &mut self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        active: &[ActiveEntry],
        _pause_confirmed: bool,
        _timeout: Duration,
    ) -> WriteOutcome {
        if request.kind == WriteKind::FreezeTick {
            return Self::refuse("a held value is written only by the session's own freeze tick");
        }
        // Every held entry counts as active, whatever the caller passed.
        let mut others = active.to_vec();
        others.extend(self.spans(None));
        self.write_inner(request, state, byte_order, &others)
    }

    fn needs_first_write(&self) -> bool {
        self.bound.is_some() && !self.proved
    }

    fn hold(&mut self, address: u32, value: Value) -> Result<(), Refusal> {
        if self.bound.is_none() {
            return Err(Refusal(
                "writing has not been bound to this game and machine".into(),
            ));
        }
        if !self.proved {
            return Err(Refusal(
                "change a value once before holding one, so it is known that changes arrive".into(),
            ));
        }
        if let WriteLock::Closed { reason } = &self.lock {
            return Err(Refusal(format!(
                "writes are off for this session: {reason}"
            )));
        }
        may_hold(&self.spans(None), Span::of(address, value.width()))?;
        self.held.push(Held { address, value });
        Ok(())
    }

    fn release(&mut self, address: u32) -> Option<Held> {
        let i = self.held.iter().position(|h| h.address == address)?;
        Some(self.held.remove(i))
    }

    fn release_all(&mut self) -> usize {
        let n = self.held.len();
        self.held.clear();
        n
    }

    fn freeze_tick(
        &mut self,
        _timeout: Duration,
        byte_order: Option<Order>,
    ) -> Vec<(Held, WriteOutcome)> {
        let mut out = Vec::new();
        let Some(session) = self.bound.as_ref().map(|b| b.session.clone()) else {
            self.held.clear();
            return out;
        };
        for held in self.held.clone() {
            let request = WriteRequest {
                session: session.clone(),
                address: held.address,
                value: held.value,
                kind: WriteKind::FreezeTick,
            };
            let others = self.spans(Some(held.address));
            let outcome = self.write_inner(&request, SessionState::Active, byte_order, &others);
            let clean = matches!(outcome, WriteOutcome::Written(_));
            out.push((held, outcome));
            if !clean {
                self.held.clear();
                break;
            }
        }
        out
    }

    fn save_state(&mut self, _timeout: Duration) -> Result<SlotFile, StateFailure> {
        Err(StateFailure::Refused(
            "save points are not available with standalone PCSX2 yet".into(),
        ))
    }

    fn load_state(
        &mut self,
        _set: &[(u32, u8)],
        _retry: bool,
        _timeout: Duration,
    ) -> Result<(), StateFailure> {
        Err(StateFailure::Refused(
            "save points are not available with standalone PCSX2 yet".into(),
        ))
    }

    fn close_writes(&mut self, reason: &str) {
        self.lock.close(reason);
        self.held.clear();
    }

    fn holds_still_by_capture(&self) -> bool {
        true
    }
}

/// The session's memory is its backend's: a [`StandaloneEmulator`] names
/// one type for both.
///
/// [`StandaloneEmulator`]: crate::cheat_finder::standalone::StandaloneEmulator
impl<S: Read + Write> MemoryBackend for PineWork<S> {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        self.backend.0.probe()
    }
    fn regions(&self) -> &[Region] {
        self.backend.0.regions()
    }
    fn capabilities(&self) -> &Capabilities {
        self.backend.0.capabilities()
    }
    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        self.backend.0.identity()
    }
    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        self.backend.0.read(addr, max_len)
    }
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        self.backend.0.frame_count()
    }
    fn is_paused(&mut self) -> Result<bool, BackendError> {
        self.backend.0.is_paused()
    }
    fn pause(&mut self) -> Result<(), BackendError> {
        self.backend.0.pause()
    }
    fn resume(&mut self) -> Result<(), BackendError> {
        self.backend.0.resume()
    }
    fn frame_advance(&mut self) -> Result<(), BackendError> {
        self.backend.0.frame_advance()
    }
}

#[cfg(test)]
#[path = "work_tests.rs"]
mod tests;
