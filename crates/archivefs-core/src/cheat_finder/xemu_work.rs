//! Changing and holding values in an xemu session: the [`WorkSession`] the
//! Cheat Finder workshop uses, through xemu's own GDB stub.
//!
//! The same rules as every other session's writes, judged here because the
//! transport is xemu's:
//!
//! - **Bound first.** Nothing is written until [`write_binding`] has
//!   passed: the profile is the xemu one and may write, the emulator build
//!   is verified (one writes were measured on, or one that passed
//!   [`XemuWork::self_check`]), and the machine holds the game that was
//!   started.
//! - **One lock.** Anything that is not exactly as expected closes writing
//!   for the rest of the session; it is never reopened.
//! - **Only the game's own memory.** A change must lie wholly inside the
//!   profile's write allowlist, be no wider than the profile allows, and be
//!   little-endian.
//! - **Checked before, read back after.** Every write is its own short GDB
//!   connection. Before writing, the game's XBE certificate must still name
//!   the started title; the bytes there before are read, the change is
//!   written and read back.
//! - **Held values** are written only by the session's own tick, at most
//!   four, none overlapping, and only after one change was seen to arrive.
//!
//! The machine is left exactly as it was found (measured on xemu 0.8.136,
//! 2026-12-04): a GDB connection pauses it, and detaching would always
//! resume it, even when the game had been paused, so the connection is
//! closed without detaching and the monitor resumes the machine only if it
//! was running. One such cycle took 4.5 ms.
//!
//! [`write_binding`]: WorkSession::write_binding

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use archivefs_memscan::{
    BackendError, BackendReport, Capabilities, ContentIdentity, FrameCount, MemoryBackend,
    ReadReply, Region,
};

use super::gdb_remote::GdbRemote;
use super::retroarch_stdin::session::Held;
use super::state_op::{SlotFile, StateFailure};
use super::work_session::WorkSession;
use super::write::{
    ActiveEntry, BatchOk, Canary, Evidence, Order, Refusal, SeriousFailure, SessionIdentity,
    SessionState, Span, Value, WriteKind, WriteLock, WriteRequest, may_hold, profile_max_width,
    profile_may_write, write_allowlist,
};
use super::write_op::WriteOutcome;
use super::xemu_backend::{PAGE, XemuBackend, title_in};

/// The one profile an xemu session writes under.
pub const PROFILE_ID: &str = super::profiles::XEMU_PROFILE_ID;

/// The builds writes were measured on: the Flatpak deployment
/// `app.xemu.xemu` 0.8.136 (its commit), and the standalone build
/// (SHA-256 of the program). Measurements 1-7, 2026-12-04. Any other build
/// is verified by [`XemuWork::self_check`] (owner 2026-12-04: no version
/// pinning).
pub const TESTED_BUILDS: &[&str] =
    &["2f8b8889edcf69fb2ba2a8691371a7bb49febeba360e9c87555379c50ba946e9"];

/// The name passed checks are remembered under. It changes whenever the
/// check itself becomes stricter, so a pass of an older, weaker check is
/// not trusted. `.2` (2026-12-05): the check also proves that the game
/// goes on drawing after its memory was read. A custom KVM build of xemu
/// (SHA-256 f3dfd4ed...) froze the game whenever its memory was read, yet
/// passed the first check and was listed above; it no longer is.
pub const CHECK_ID: &str = "xbox-xemu.2";

/// Two places in the console's graphics chip that change with every
/// picture a game draws (the command buffer's put and get positions, and
/// the address of the picture on screen), read through the debugger.
const DRAWING_AT: [(u64, usize); 2] = [(0xFD00_3240, 8), (0xFD60_0800, 4)];
/// How long the check waits, in all, to see the game draw.
const DRAWING_TRIES: usize = 20;
const DRAWING_PAUSE: Duration = Duration::from_millis(150);

/// The longest one GDB answer may take.
const ANSWER: Duration = Duration::from_secs(5);

/// Why a write cycle did not end cleanly.
enum Trouble {
    /// The machine no longer holds the started game.
    OtherGame(String),
    /// xemu did not answer as expected, or the value did not read back.
    Answer(String),
}

struct Bound {
    session: String,
}

pub struct XemuWork<S: Read + Write> {
    backend: XemuBackend<S>,
    /// xemu's GDB socket, in the session folder.
    gdb_socket: PathBuf,
    /// The build this session started (Flatpak commit, or the program's
    /// SHA-256).
    build: String,
    /// Writes are known to work on this build.
    verified: bool,
    bound: Option<Bound>,
    lock: WriteLock,
    held: Vec<Held>,
    /// A checked change has been seen to arrive in this session.
    proved: bool,
}

/// Where the self-check puts its one byte back: the first byte a game may
/// be changed in.
const SELF_CHECK_AT: u32 = 0x0010_0000;

impl<S: Read + Write> XemuWork<S> {
    pub fn new(backend: XemuBackend<S>, gdb_socket: PathBuf, build: String) -> Self {
        let verified = TESTED_BUILDS.contains(&build.as_str());
        Self {
            backend,
            gdb_socket,
            build,
            verified,
            bound: None,
            lock: WriteLock::Open,
            held: Vec::new(),
            proved: false,
        }
    }

    /// What names the running xemu build (a Flatpak deployment, or the
    /// program file's SHA-256).
    pub fn build(&self) -> &str {
        &self.build
    }

    /// Whether writes are known to work on this build.
    pub fn verified(&self) -> bool {
        self.verified
    }

    /// Marks the build verified (a remembered earlier self-check).
    pub fn set_verified(&mut self, verified: bool) {
        self.verified = verified;
    }

    /// Checks that changing values works on this build, before anything is
    /// changed for the person: the running game is the one started, one
    /// byte is written and read back, then put back and read back, all
    /// while the machine is paused. The game must also go on drawing
    /// pictures after its whole memory was read the way a search reads it:
    /// a build that freezes the game then never passes. On success the
    /// build counts as verified (the caller may remember it under
    /// [`CHECK_ID`]).
    pub fn self_check(&mut self) -> Result<(), String> {
        let answer = |e: BackendError| e.to_string();
        let not_held = |e: BackendError| format!("xemu does not hold this session's game ({e})");
        self.backend.identity().map_err(not_held)?;
        let was_paused = self.backend.is_paused().map_err(answer)?;
        if was_paused {
            self.backend.resume().map_err(answer)?;
        }
        let checked = (|| {
            self.still_drawing().map_err(|why| {
                format!("the game has to be running and on screen for the check ({why})")
            })?;
            // What a search does, twice: the game held for a moment, its
            // memory read, the game let go again.
            for _ in 0..2 {
                self.backend.identity().map_err(not_held)?;
            }
            self.backend.pause().map_err(answer)?;
            let changed = self.flip_one_byte();
            self.backend.resume().map_err(answer)?;
            changed?;
            self.still_drawing()
                .map_err(|why| format!("the game stopped after its memory was read ({why})"))
        })();
        if was_paused {
            self.backend.pause().map_err(answer)?;
        }
        checked?;
        self.verified = true;
        Ok(())
    }

    /// One byte changed and read back, then put back and read back, on a
    /// paused machine.
    fn flip_one_byte(&mut self) -> Result<(), String> {
        let old = self
            .backend
            .read(u64::from(SELF_CHECK_AT), 1)
            .map_err(|e| e.to_string())?
            .bytes;
        let [old] = old[..] else {
            return Err("xemu did not read one byte".to_string());
        };
        let flipped = self.cycle(SELF_CHECK_AT, &[old ^ 0xFF]);
        let put_back = self.cycle(SELF_CHECK_AT, &[old]);
        match (flipped, put_back) {
            (Ok(_), Ok(_)) => Ok(()),
            (Err(Trouble::OtherGame(why) | Trouble::Answer(why)), _)
            | (_, Err(Trouble::OtherGame(why) | Trouble::Answer(why))) => Err(why),
        }
    }

    /// What the graphics chip holds at [`DRAWING_AT`] now. The machine must
    /// be running; it is running again afterwards.
    fn drawing_mark(&mut self) -> Result<Vec<u8>, String> {
        let told = |e: std::io::Error| format!("xemu's debugger: {e}");
        let stream = UnixStream::connect(&self.gdb_socket).map_err(told)?;
        stream
            .set_read_timeout(Some(ANSWER))
            .and_then(|()| stream.set_write_timeout(Some(ANSWER)))
            .map_err(told)?;
        let read = (|| {
            let mut gdb = GdbRemote::connect(stream)?;
            gdb.set_physical(true)?;
            let mut mark = Vec::new();
            for (at, len) in DRAWING_AT {
                mark.extend(gdb.read_memory(at, len)?);
            }
            Ok::<_, BackendError>(mark)
        })();
        // The connection paused the machine and is closed without detaching.
        self.backend.resume().map_err(|e| e.to_string())?;
        read.map_err(|e| e.to_string())
    }

    /// The running game draws new pictures: the graphics chip moves on
    /// within a few seconds.
    fn still_drawing(&mut self) -> Result<(), String> {
        let first = self.drawing_mark()?;
        for _ in 0..DRAWING_TRIES {
            std::thread::sleep(DRAWING_PAUSE);
            if self.drawing_mark()? != first {
                return Ok(());
            }
        }
        Err("it is drawing no new pictures".into())
    }

    /// The memory backend under the work.
    pub fn backend(&mut self) -> &mut XemuBackend<S> {
        &mut self.backend
    }

    pub fn held(&self) -> &[Held] {
        &self.held
    }

    fn refuse(why: impl Into<String>) -> WriteOutcome {
        WriteOutcome::Refused(Refusal(why.into()))
    }

    /// Everything that can be judged without touching xemu.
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
        let big = matches!(
            request.value,
            Value::U16 {
                order: Order::Big,
                ..
            } | Value::U32 {
                order: Order::Big,
                ..
            }
        );
        if width > 1 && (byte_order != Some(Order::Little) || big) {
            return Err("Xbox values are little-endian".into());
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

    /// One write over its own GDB connection, leaving the machine paused or
    /// running exactly as it was. Returns the bytes there before.
    fn cycle(&mut self, address: u32, bytes: &[u8]) -> Result<Vec<u8>, Trouble> {
        let answer = |e: BackendError| Trouble::Answer(e.to_string());
        let was_paused = self.backend.is_paused().map_err(answer)?;
        let done = self.cycle_on_paused(address, bytes);
        // The GDB connection paused the machine and was closed without
        // detaching: only a machine that was running is resumed.
        if !was_paused && let Err(e) = self.backend.resume() {
            return Err(done.err().unwrap_or(Trouble::Answer(format!(
                "xemu did not resume after the change ({e})"
            ))));
        }
        done
    }

    fn cycle_on_paused(&mut self, address: u32, bytes: &[u8]) -> Result<Vec<u8>, Trouble> {
        let answer = |e: BackendError| Trouble::Answer(e.to_string());
        let page_at = self
            .backend
            .title_at()
            .ok_or_else(|| Trouble::OtherGame("the game was not found in memory".into()))?;
        let stream = UnixStream::connect(&self.gdb_socket)
            .map_err(|e| Trouble::Answer(format!("xemu's debugger: {e}")))?;
        stream
            .set_read_timeout(Some(ANSWER))
            .and_then(|()| stream.set_write_timeout(Some(ANSWER)))
            .map_err(|e| Trouble::Answer(format!("xemu's debugger: {e}")))?;
        let mut gdb = GdbRemote::connect(stream).map_err(answer)?;
        gdb.set_physical(true).map_err(answer)?;
        let page = gdb.read_memory(page_at, PAGE).map_err(answer)?;
        let expected = self.backend.expected_title_id();
        match title_in(&page) {
            Some(title) if title.title_id == expected => {}
            Some(title) => {
                return Err(Trouble::OtherGame(format!(
                    "xemu is running {} ({:08X})",
                    title.title_name, title.title_id
                )));
            }
            None => return Err(Trouble::OtherGame("the game's header is gone".into())),
        }
        let before = gdb
            .read_memory(u64::from(address), bytes.len())
            .map_err(answer)?;
        gdb.write_memory(u64::from(address), bytes)
            .map_err(answer)?;
        // Dropped without detaching: the machine stays paused (see above).
        drop(gdb);
        Ok(before)
    }

    fn evidence(&self, request: &WriteRequest, reason: &str, replies: String) -> Box<Evidence> {
        Box::new(Evidence {
            session: request.session.clone(),
            identity: SessionIdentity {
                session: request.session.clone(),
                system: "Xbox (xemu)".into(),
                basename: format!("{:08X}", self.backend.expected_title_id()),
                crc32: self.backend.expected_title_id(),
            },
            profile_id: PROFILE_ID.into(),
            request: request.clone(),
            command_text: format!(
                "GDB: check the game's certificate, read, write and read back {} byte(s) at \
                 physical {:#x}",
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
        let bytes = request.value.bytes();
        match self.cycle(request.address, &bytes) {
            Ok(before) => {
                if request.kind == WriteKind::SetOnce {
                    self.proved = true;
                }
                // xemu's monitor is the session's word on pausing; the
                // write left the machine as it was.
                let paused = self.backend.is_paused().unwrap_or(false);
                WriteOutcome::Written(BatchOk { before, paused })
            }
            Err(Trouble::OtherGame(what)) => {
                let reason = format!("xemu no longer holds this session's game ({what})");
                self.lock.close(&reason);
                self.held.clear();
                WriteOutcome::NotVerified {
                    reason,
                    replies: Vec::new(),
                }
            }
            Err(Trouble::Answer(what)) => {
                let reason = "xemu did not take the change as expected".to_string();
                self.lock.close(&reason);
                self.held.clear();
                WriteOutcome::Failed {
                    evidence: self.evidence(request, &reason, what),
                    failure: SeriousFailure { reason },
                }
            }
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

impl<S: Read + Write> WorkSession for XemuWork<S> {
    fn memory(&mut self) -> &mut dyn MemoryBackend {
        &mut self.backend
    }

    /// The emulator build a cheat was found on.
    fn running_identity(&self) -> Option<String> {
        Some(self.build.clone())
    }

    fn write_binding(&mut self, finder_session: &str, profile_id: &str) -> Result<(), String> {
        let result = (|| {
            if profile_id != PROFILE_ID || !profile_may_write(profile_id) {
                return Err("changing values is not available for this machine".to_string());
            }
            if !self.verified {
                return Err(
                    "this xemu build has not been checked for changing values yet".to_string(),
                );
            }
            if finder_session.is_empty() {
                return Err("the session has no name".to_string());
            }
            // Read only: finds the game's header again and checks it. The
            // game is running while it is read, so one unlucky read is
            // tried again before writing is closed for the session.
            let mut held = self.backend.identity();
            for _ in 0..2 {
                if held.is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
                held = self.backend.identity();
            }
            held.map_err(|e| format!("xemu does not hold this session's game ({e})"))?;
            Ok(())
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
            "save points are not available with xemu yet".into(),
        ))
    }

    fn load_state(
        &mut self,
        _set: &[(u32, u8)],
        _retry: bool,
        _timeout: Duration,
    ) -> Result<(), StateFailure> {
        Err(StateFailure::Refused(
            "save points are not available with xemu yet".into(),
        ))
    }

    fn close_writes(&mut self, reason: &str) {
        self.lock.close(reason);
        self.held.clear();
    }
}

/// The session's memory is its backend's: a [`StandaloneEmulator`] names
/// one type for both.
///
/// [`StandaloneEmulator`]: super::standalone::StandaloneEmulator
impl<S: Read + Write> MemoryBackend for XemuWork<S> {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        self.backend.probe()
    }
    fn regions(&self) -> &[Region] {
        self.backend.regions()
    }
    fn capabilities(&self) -> &Capabilities {
        self.backend.capabilities()
    }
    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        self.backend.identity()
    }
    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        self.backend.read(addr, max_len)
    }
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        self.backend.frame_count()
    }
    fn is_paused(&mut self) -> Result<bool, BackendError> {
        self.backend.is_paused()
    }
    fn pause(&mut self) -> Result<(), BackendError> {
        self.backend.pause()
    }
    fn resume(&mut self) -> Result<(), BackendError> {
        self.backend.resume()
    }
    fn frame_advance(&mut self) -> Result<(), BackendError> {
        self.backend.frame_advance()
    }
}

#[cfg(test)]
mod tests;
