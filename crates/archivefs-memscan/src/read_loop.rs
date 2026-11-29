//! The verified read loop: no fixed chunk size, every reply checked.

use std::fmt;

use crate::backend::{BackendError, MemoryBackend};
use crate::progress::{Cancellation, Progress, ProgressSink};
use crate::region::Region;

/// Request size for the stdin transport. Prime, so it never divides a
/// power-of-two block boundary and boundaries show up as short replies.
pub const REQUEST_CAP_STDIN: usize = 65_521;

/// Request size for a datagram transport: prime and below the measured
/// ~21,800-byte reply limit.
pub const REQUEST_CAP_UDP: usize = 16_381;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadOptions {
    /// The most bytes asked for in one request. Must be at least 1.
    pub request_cap: usize,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            request_cap: REQUEST_CAP_STDIN,
        }
    }
}

/// Bytes read from one range, with where replies ended short.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeRead {
    pub start: u64,
    pub bytes: Vec<u8>,
    /// Addresses at which a reply ended before the requested length: evidence
    /// of a block boundary in the backend.
    pub short_reply_ends: Vec<u64>,
    /// The largest single reply seen.
    pub largest_reply: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The range is empty, overflows, or lies outside the region.
    InvalidRange {
        start: u64,
        len: u64,
    },
    /// `request_cap` is zero.
    InvalidRequestCap,
    /// The reply answered a different address.
    EchoMismatch {
        requested: u64,
        echoed: u64,
    },
    /// The reply carried no bytes. Missing memory is never guessed.
    EmptyReply {
        addr: u64,
    },
    /// The reply carried more bytes than requested.
    Overlong {
        addr: u64,
        requested: usize,
        returned: usize,
    },
    Backend {
        addr: u64,
        source: BackendError,
    },
    Cancelled,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRange { start, len } => {
                write!(f, "invalid read range {start:#x} + {len:#x}")
            }
            Self::InvalidRequestCap => write!(f, "the request size must be at least 1 byte"),
            Self::EchoMismatch { requested, echoed } => write!(
                f,
                "asked for {requested:#x} but the reply was for {echoed:#x}"
            ),
            Self::EmptyReply { addr } => write!(f, "no bytes returned at {addr:#x}"),
            Self::Overlong {
                addr,
                requested,
                returned,
            } => write!(
                f,
                "asked for {requested} bytes at {addr:#x} but got {returned}"
            ),
            Self::Backend { addr, source } => write!(f, "reading {addr:#x}: {source}"),
            Self::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for ReadError {}

/// Reads `[start, start + len)` inside `region`, continuing from
/// `address + bytes returned` after every reply.
///
/// Every reply must echo the requested address and return between 1 and the
/// requested number of bytes; anything else stops the read with an error.
///
/// Limit: a reply carrying extra bytes but still no longer than requested
/// cannot be told apart from a block boundary by its length. Adapters must
/// parse each reply strictly (count exactly the bytes the frontend sent), and
/// the backend contract's two paused passes catch the resulting shift.
pub fn read_range(
    backend: &mut dyn MemoryBackend,
    region: &Region,
    start: u64,
    len: u64,
    options: &ReadOptions,
    progress: &dyn ProgressSink,
    cancel: &Cancellation,
) -> Result<RangeRead, ReadError> {
    if options.request_cap == 0 {
        return Err(ReadError::InvalidRequestCap);
    }
    if len == 0 || !region.contains_range(start, len) {
        return Err(ReadError::InvalidRange { start, len });
    }
    let capacity = usize::try_from(len).map_err(|_| ReadError::InvalidRange { start, len })?;
    let mut out = RangeRead {
        start,
        bytes: Vec::with_capacity(capacity),
        short_reply_ends: Vec::new(),
        largest_reply: 0,
    };
    let end = start + len;
    let mut addr = start;
    while addr < end {
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        let remaining = end - addr;
        let want =
            usize::try_from(remaining).map_or(options.request_cap, |r| r.min(options.request_cap));
        let reply = backend
            .read(addr, want)
            .map_err(|source| ReadError::Backend { addr, source })?;
        if reply.echoed_addr != addr {
            return Err(ReadError::EchoMismatch {
                requested: addr,
                echoed: reply.echoed_addr,
            });
        }
        let got = reply.bytes.len();
        if got == 0 {
            return Err(ReadError::EmptyReply { addr });
        }
        if got > want {
            return Err(ReadError::Overlong {
                addr,
                requested: want,
                returned: got,
            });
        }
        out.bytes.extend_from_slice(&reply.bytes);
        out.largest_reply = out.largest_reply.max(got);
        addr += got as u64;
        if got < want {
            out.short_reply_ends.push(addr);
        }
        progress.report(&Progress {
            region: region.id,
            bytes_done: addr - start,
            bytes_total: len,
        });
    }
    Ok(out)
}
