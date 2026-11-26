//! Phase 2 write path, W1a: the pure part (no I/O, no process, no clock).
//!
//! **Tier A, for the reviewer.** Design: ledger
//! `PHASE2-CHEAT-WORKSHOP-DESIGN-rev3.md` §4 (R1-R4) and §5, accepted by the
//! owner 2026-11-26 with O1-O4. Nothing here sends anything: W1b wires it to
//! the session. What this module guarantees:
//!
//! - **R1, one renderer.** The only command text that can write memory is
//!   made by [`render_write`] from a typed [`WriteRequest`]:
//!   `WRITE_CORE_MEMORY <addr lowercase hex>` then each byte as two hex
//!   digits, single spaces, one `\n`, nothing else. RetroArch 1.21.0 writes
//!   0x00 for any further token or trailing whitespace (command.c:1059-1064),
//!   so the renderer is the protection. A value people type is parsed by
//!   [`parse_value`] (decimal digits only) before any request exists.
//! - **R2, checks before a batch.** [`WriteGate::check`]: the write lock is
//!   open, the profile may write, the half-open range lies inside one
//!   allowlisted RAM region, the width is supported, no overlap with another
//!   active entry, and a set-once write or restore has a confirmed pause.
//! - **R2, one atomic batch.** [`Batch`] holds, as one text for one pipe write:
//!   `GET_STATUS`, canary read, pre-read, write, read-back, `GET_STATUS`.
//!   [`Batch::verify`] accepts the replies only if every one is present, in
//!   order, for the right address and exactly as expected; anything else is a
//!   [`SeriousFailure`].
//! - **R3.** A serious failure closes the [`WriteLock`] for the rest of the
//!   session and returns an [`Evidence`] record; nothing reopens it.
//! - **R4.** Only the allowlists in [`write_allowlist`] are writable; every
//!   other address, ROM, banked or unmapped, is refused.

use archivefs_memscan::ByteOrder;

use super::retroarch_stdin::protocol::{ContentStatus, MemoryReply, Parsed, Request, Status, clip};

/// Largest batch text (one pipe write stays atomic below `PIPE_BUF`).
pub const BATCH_TEXT_LIMIT: usize = 4096;
/// At most this many active (frozen or pending) entries (D2).
pub const MAX_ACTIVE_ENTRIES: usize = 4;

/// A value of a supported type. Phase 2 enables `U8` and `U16` only; the
/// width is carried by the type so wider types can be added later behind
/// their own measured profile and review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    U8(u8),
    U16 { value: u16, order: Order },
}

/// Byte order of a multi-byte value: known, never `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Little,
    Big,
}

impl Order {
    /// `None` for an unknown byte order: no multi-byte write is possible.
    pub fn from_memscan(order: ByteOrder) -> Option<Self> {
        match order {
            ByteOrder::Little => Some(Self::Little),
            ByteOrder::Big => Some(Self::Big),
            ByteOrder::Unknown => None,
        }
    }
}

/// The kind of value a person is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    U8,
    U16(Order),
}

impl Value {
    pub fn width(&self) -> u32 {
        match self {
            Self::U8(_) => 1,
            Self::U16 { .. } => 2,
        }
    }

    /// The bytes in memory order.
    pub fn bytes(&self) -> Vec<u8> {
        match *self {
            Self::U8(v) => vec![v],
            Self::U16 {
                value,
                order: Order::Little,
            } => value.to_le_bytes().to_vec(),
            Self::U16 {
                value,
                order: Order::Big,
            } => value.to_be_bytes().to_vec(),
        }
    }

    /// The value read back from memory bytes of the same type.
    pub fn from_bytes(ty: ValueType, bytes: &[u8]) -> Option<Self> {
        match (ty, bytes) {
            (ValueType::U8, [b]) => Some(Self::U8(*b)),
            (ValueType::U16(order), [a, b]) => Some(Self::U16 {
                value: match order {
                    Order::Little => u16::from_le_bytes([*a, *b]),
                    Order::Big => u16::from_be_bytes([*a, *b]),
                },
                order,
            }),
            _ => None,
        }
    }
}

/// A value as people type it: decimal digits only (surrounding spaces
/// trimmed), inside the type's range. Signs, hex, separators, decimals and
/// anything else are refused.
pub fn parse_value(text: &str, ty: ValueType) -> Result<Value, String> {
    let t = text.trim();
    if t.is_empty() || t.len() > 5 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "type a whole number from 0 to {}, digits only",
            max_of(ty)
        ));
    }
    let n: u32 = t.parse().map_err(|_| "not a number".to_string())?;
    if n > max_of(ty) {
        return Err(format!("{n} is more than {}", max_of(ty)));
    }
    Ok(match ty {
        ValueType::U8 => Value::U8(n as u8),
        ValueType::U16(order) => Value::U16 {
            value: n as u16,
            order,
        },
    })
}

fn max_of(ty: ValueType) -> u32 {
    match ty {
        ValueType::U8 => u8::MAX.into(),
        ValueType::U16(_) => u16::MAX.into(),
    }
}

/// A half-open address range `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    /// Exclusive; `u64` so a range may end at 2^32.
    pub end: u64,
}

impl Span {
    pub fn of(address: u32, width: u32) -> Self {
        Self {
            start: address,
            end: u64::from(address) + u64::from(width),
        }
    }

    pub fn len(&self) -> u64 {
        self.end - u64::from(self.start)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains(&self, inner: &Span) -> bool {
        inner.start >= self.start && inner.end <= self.end && !inner.is_empty()
    }

    pub fn overlaps(&self, other: &Span) -> bool {
        u64::from(self.start) < other.end && u64::from(other.start) < self.end
    }
}

/// Writable RAM for a profile (R4), an EmuWiz allowlist, not RetroArch's
/// CONST flag. Empty: the profile cannot write. Phase 2 W1 enables the
/// Spectrum 48K (Fuse) RAM; the Game Boy WRAM bank 0 list is defined for W7
/// but writing stays off for it ([`profile_may_write`]) until measured.
pub fn write_allowlist(profile_id: &str) -> &'static [Span] {
    const FUSE_48K: [Span; 1] = [Span {
        start: 0x4000,
        end: 0x1_0000,
    }];
    const GAMBATTE_WRAM0: [Span; 1] = [Span {
        start: 0xC000,
        end: 0xD000,
    }];
    match profile_id {
        "spectrum-48k-fuse" => &FUSE_48K,
        "game-boy-gambatte" => &GAMBATTE_WRAM0,
        _ => &[],
    }
}

/// Write is measured [M] and enabled for this profile (R2.2). Only the
/// Spectrum 48K on Fuse in W1; Game Boy on gambatte follows in W7.
pub fn profile_may_write(profile_id: &str) -> bool {
    profile_id == "spectrum-48k-fuse"
}

/// Read-only bytes whose values prove the memory mapping (R0). Recorded at
/// session start; every batch reads them again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canary {
    pub address: u32,
    pub bytes: Vec<u8>,
}

/// The identity a batch's two `GET_STATUS` replies must show (R2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIdentity {
    /// The finder's own session id (never sent; ties evidence to a session).
    pub session: String,
    pub basename: String,
    /// Never 0: a zero CRC is an identity failure.
    pub crc32: u32,
}

/// The only way to ask for a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteRequest {
    pub session: String,
    pub address: u32,
    pub value: Value,
    pub kind: WriteKind,
}

/// §5.1: a set-once write (and a restore) needs a confirmed pause; a freeze
/// tick may run while the game plays, best effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    SetOnce,
    Restore,
    FreezeTick,
}

impl WriteKind {
    fn needs_pause(self) -> bool {
        matches!(self, Self::SetOnce | Self::Restore)
    }
}

/// R1: the write command text, exactly.
pub fn render_write(address: u32, bytes: &[u8]) -> String {
    let mut line = format!("WRITE_CORE_MEMORY {address:x}");
    for b in bytes {
        line.push_str(&format!(" {b:02x}"));
    }
    line.push('\n');
    line
}

/// RetroArch's reply to a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteReply {
    /// `WRITE_CORE_MEMORY <addr %x> <count %u>`.
    Written { address: u32, count: u32 },
    /// `WRITE_CORE_MEMORY <addr %x> -1 <message>`.
    Refused { address: u32, message: String },
}

const WRITE_PREFIX: &str = "WRITE_CORE_MEMORY ";

/// `%x` as RetroArch prints it: lowercase, no prefix, no leading zeros.
fn printf_hex(s: &str) -> Option<u32> {
    let ok = !s.is_empty()
        && s.len() <= 8
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && (s == "0" || !s.starts_with('0'));
    ok.then(|| u32::from_str_radix(s, 16).ok()).flatten()
}

/// `%u`: decimal digits, no leading zeros.
fn printf_unsigned(s: &str) -> Option<u32> {
    let ok = !s.is_empty()
        && s.len() <= 10
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s == "0" || !s.starts_with('0'));
    ok.then(|| s.parse().ok()).flatten()
}

/// Parses one stdout line (newline already removed) as a write reply.
pub fn parse_write(line: &str) -> Parsed<WriteReply> {
    let Some(rest) = line.strip_prefix(WRITE_PREFIX) else {
        return Parsed::NotThisReply;
    };
    let malformed = |why: &str| Parsed::Malformed(format!("{why}: {}", clip(line)));
    let Some((addr, tail)) = rest.split_once(' ') else {
        return malformed("no byte count");
    };
    let Some(address) = printf_hex(addr) else {
        return malformed("address is not in RetroArch's format");
    };
    if let Some(message) = tail.strip_prefix("-1 ") {
        if message.is_empty() || message.trim() != message {
            return malformed("refusal without a message");
        }
        return Parsed::Reply(WriteReply::Refused {
            address,
            message: message.to_string(),
        });
    }
    match printf_unsigned(tail) {
        Some(count) => Parsed::Reply(WriteReply::Written { address, count }),
        None => malformed("byte count is not in RetroArch's format"),
    }
}

/// An active (frozen or pending) entry's range, for the overlap rule (R2.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveEntry {
    pub span: Span,
}

/// The session's write lock (R3). Open until a serious failure; never
/// reopened in the same session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteLock {
    Open,
    Closed { reason: String },
}

impl WriteLock {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Open)
    }

    /// Closes for good; a second close keeps the first reason.
    pub fn close(&mut self, reason: &str) {
        if self.is_open() {
            *self = Self::Closed {
                reason: reason.to_string(),
            };
        }
    }
}

/// What a write gate knows about the session (R2 items 1-6).
#[derive(Debug, Clone)]
pub struct WriteGate<'a> {
    pub session: &'a str,
    pub profile_id: &'a str,
    /// The profile's measured byte order, if known.
    pub byte_order: Option<Order>,
    pub lock: &'a WriteLock,
    /// Active entries other than the one being written.
    pub active: &'a [ActiveEntry],
    /// The last exchange confirmed the game paused.
    pub pause_confirmed: bool,
}

/// Why a request was refused before any command existed. Not a serious
/// failure: nothing was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

impl WriteGate<'_> {
    /// R2 items 1-6. `Ok` means a batch may be built.
    pub fn check(&self, req: &WriteRequest) -> Result<Span, Refusal> {
        let refuse = |why: &str| Err(Refusal(why.to_string()));
        if req.session != self.session {
            return refuse("this request belongs to another session");
        }
        if let WriteLock::Closed { reason } = self.lock {
            return Err(Refusal(format!(
                "writes are off for this session: {reason}"
            )));
        }
        if !profile_may_write(self.profile_id) {
            return refuse("writing is not available for this machine and core yet");
        }
        if let Value::U16 { order, .. } = req.value
            && self.byte_order != Some(order)
        {
            return refuse("this machine's byte order is not the one the value uses");
        }
        let span = Span::of(req.address, req.value.width());
        if !write_allowlist(self.profile_id)
            .iter()
            .any(|r| r.contains(&span))
        {
            return refuse("this address is not in the machine's writable memory");
        }
        if self.active.iter().any(|e| e.span.overlaps(&span)) {
            return refuse("this overlaps another value that is being changed");
        }
        if req.kind == WriteKind::FreezeTick && self.active.len() >= MAX_ACTIVE_ENTRIES {
            return refuse("at most 4 values can be held at once");
        }
        if req.kind.needs_pause() && !self.pause_confirmed {
            return refuse("pause the game first");
        }
        Ok(span)
    }
}

/// One atomic batch (R2): the exact text and what each reply must be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub request: WriteRequest,
    pub identity: SessionIdentity,
    pub canary: Canary,
    /// The whole batch, sent as one pipe write.
    pub text: String,
}

/// The six replies of a batch, in order, as the link parsed them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReplies {
    pub status_before: Status,
    pub canary: MemoryReply,
    pub pre_read: MemoryReply,
    pub write: WriteReply,
    pub read_back: MemoryReply,
    pub status_after: Status,
}

/// A batch whose replies all passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchOk {
    /// The target's bytes just before the write (the original, §6).
    pub before: Vec<u8>,
    pub paused: bool,
}

/// R3: everything kept about a serious failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub session: String,
    pub request: WriteRequest,
    pub command_text: String,
    pub replies: String,
    pub canary: Canary,
    pub reason: String,
}

/// A serious failure: the write lock must close (R3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriousFailure {
    pub reason: String,
}

impl Batch {
    /// Builds the batch for a request that passed [`WriteGate::check`].
    pub fn build(
        request: WriteRequest,
        identity: SessionIdentity,
        canary: Canary,
    ) -> Result<Self, Refusal> {
        if identity.crc32 == 0 {
            return Err(Refusal(
                "the game's identity (CRC) is not known, so nothing is written".into(),
            ));
        }
        if canary.bytes.is_empty() || canary.bytes.len() > 64 {
            return Err(Refusal("the machine check bytes are not set".into()));
        }
        let width = request.value.width();
        let read = |address: u32, len: u32| Request::ReadCoreMemory { address, len }.line();
        let mut text = String::new();
        text.push_str(&Request::GetStatus.line());
        text.push_str(&read(canary.address, canary.bytes.len() as u32));
        text.push_str(&read(request.address, width));
        text.push_str(&render_write(request.address, &request.value.bytes()));
        text.push_str(&read(request.address, width));
        text.push_str(&Request::GetStatus.line());
        if text.len() > BATCH_TEXT_LIMIT {
            return Err(Refusal("the batch is too long".into()));
        }
        Ok(Self {
            request,
            identity,
            canary,
            text,
        })
    }

    /// R2: every reply exactly as expected, else a serious failure.
    pub fn verify(&self, replies: &BatchReplies) -> Result<BatchOk, SeriousFailure> {
        let fail = |why: String| Err(SeriousFailure { reason: why });
        let need_pause = self.request.kind.needs_pause();
        let status = |s: &Status, which: &str| -> Result<bool, String> {
            match s {
                Status::Contentless => Err(format!("{which}: RetroArch reports no game")),
                Status::Content(ContentStatus {
                    paused,
                    basename,
                    crc32,
                    ..
                }) => {
                    if *crc32 == 0 || *crc32 != self.identity.crc32 {
                        return Err(format!(
                            "{which}: game CRC {crc32:08x} is not {:08x}",
                            self.identity.crc32
                        ));
                    }
                    if *basename != self.identity.basename {
                        return Err(format!("{which}: another game is loaded"));
                    }
                    if need_pause && !paused {
                        return Err(format!("{which}: the game is not paused"));
                    }
                    Ok(*paused)
                }
            }
        };
        let paused = match status(&replies.status_before, "status before") {
            Ok(p) => p,
            Err(e) => return fail(e),
        };
        let width = self.request.value.width() as usize;
        let bytes_at = |r: &MemoryReply, address: u32, len: usize, which: &str| match r {
            MemoryReply::Bytes { address: a, bytes } if *a == address && bytes.len() == len => {
                Ok(bytes.clone())
            }
            MemoryReply::Bytes { address: a, bytes } if *a == address => {
                Err(format!("{which}: {} bytes instead of {len}", bytes.len()))
            }
            MemoryReply::Bytes { address: a, .. } | MemoryReply::Refused { address: a, .. }
                if *a != address =>
            {
                Err(format!("{which}: reply for {a:#x}, not {address:#x}"))
            }
            MemoryReply::Refused { message, .. } => Err(format!("{which}: refused: {message}")),
            MemoryReply::Bytes { .. } => unreachable!("covered above"),
        };
        match bytes_at(
            &replies.canary,
            self.canary.address,
            self.canary.bytes.len(),
            "machine check",
        ) {
            Ok(b) if b == self.canary.bytes => {}
            Ok(_) => return fail("machine check: the check bytes changed".into()),
            Err(e) => return fail(e),
        }
        let before = match bytes_at(&replies.pre_read, self.request.address, width, "pre-read") {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        match &replies.write {
            WriteReply::Written { address, count }
                if *address == self.request.address && *count as usize == width => {}
            WriteReply::Written { address, count } => {
                return fail(format!(
                    "write: reply {address:#x} {count}, not {:#x} {width}",
                    self.request.address
                ));
            }
            WriteReply::Refused { address, message } => {
                return fail(format!("write {address:#x} refused: {message}"));
            }
        }
        match bytes_at(&replies.read_back, self.request.address, width, "read-back") {
            Ok(b) if b == self.request.value.bytes() => {}
            Ok(b) => {
                return fail(format!(
                    "read-back: {b:02x?}, not the written {:02x?}",
                    self.request.value.bytes()
                ));
            }
            Err(e) => return fail(e),
        }
        if let Err(e) = status(&replies.status_after, "status after") {
            return fail(e);
        }
        Ok(BatchOk { before, paused })
    }

    /// The evidence record for a serious failure.
    pub fn evidence(&self, replies: &str, failure: &SeriousFailure) -> Evidence {
        Evidence {
            session: self.identity.session.clone(),
            request: self.request.clone(),
            command_text: self.text.clone(),
            replies: replies.to_string(),
            canary: self.canary.clone(),
            reason: failure.reason.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
