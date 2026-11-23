//! The read-only backend contract.

use std::fmt;

use crate::capability::Capabilities;
use crate::region::Region;

/// What the running content is, as the backend reports it. Snapshots are
/// compared only when this is identical.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContentIdentity {
    pub content_name: String,
    /// The backend's content checksum, when it reports one.
    pub content_crc32: Option<u32>,
}

/// The result of probing a backend. Labels such as `system` are recorded as
/// reported and are never used to decide identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendReport {
    pub frontend: String,
    pub frontend_version: Option<String>,
    pub core: String,
    pub system_label: Option<String>,
    pub identity: ContentIdentity,
}

/// Where a frame count came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameBasis {
    /// The emulator itself reported the number.
    Reported,
    /// The adapter counted the single frames it stepped, and a verified
    /// in-game counter moved by exactly that many.
    CountedVerified,
    /// The adapter counted the single frames it stepped; nothing confirmed it.
    CountedUnverified,
}

impl FrameBasis {
    pub const fn is_verified(self) -> bool {
        !matches!(self, Self::CountedUnverified)
    }
}

/// A frame number and its basis.
///
/// Numbers are comparable only within one `epoch`. An adapter that counts
/// frames itself starts a new epoch whenever it loses count (for example
/// after the game was resumed and ran freely); an emulator-reported
/// counter keeps one epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameCount {
    pub value: u64,
    pub basis: FrameBasis,
    pub epoch: u32,
}

/// One reply to a read request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadReply {
    /// The address the reply says it answers.
    pub echoed_addr: u64,
    /// The bytes returned. May be fewer than requested (end of a block).
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// No reply in time.
    Timeout,
    /// The channel to the emulator failed.
    Transport(String),
    /// The emulator answered with a refusal (for example, no memory map).
    Refused(String),
    /// The reply could not be understood.
    Protocol(String),
    /// The emulator is no longer running.
    NotRunning,
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => write!(f, "the emulator did not reply in time"),
            Self::Transport(msg) => write!(f, "the connection to the emulator failed: {msg}"),
            Self::Refused(msg) => write!(f, "the emulator refused the request: {msg}"),
            Self::Protocol(msg) => write!(f, "the emulator's reply was not understood: {msg}"),
            Self::NotRunning => write!(f, "the emulator is no longer running"),
        }
    }
}

impl std::error::Error for BackendError {}

/// A read-only view of a running emulator's memory.
///
/// Phase 1 has no write, freeze or state-load method; adding one is a
/// separate, independently reviewed change.
pub trait MemoryBackend {
    /// Identifies the frontend, core and content.
    fn probe(&mut self) -> Result<BackendReport, BackendError>;

    /// Regions discovered at probe time.
    fn regions(&self) -> &[Region];

    /// Capabilities measured at probe time.
    fn capabilities(&self) -> &Capabilities;

    /// The content identity right now.
    fn identity(&mut self) -> Result<ContentIdentity, BackendError>;

    /// Reads up to `max_len` bytes at `addr`. The reply may be shorter.
    /// Callers must use [`crate::read_range`], which verifies every reply.
    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError>;

    /// A frame number, when the backend can give one, and its basis.
    /// `Ok(None)` means "not known", never "zero". Values are comparable only
    /// while the backend keeps giving `Some`.
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError>;

    fn is_paused(&mut self) -> Result<bool, BackendError>;
    fn pause(&mut self) -> Result<(), BackendError>;
    fn resume(&mut self) -> Result<(), BackendError>;
    fn frame_advance(&mut self) -> Result<(), BackendError>;
}
