//! Phase 4 Stage A: RetroArch's standard error, read live, for the lines
//! that say which memory it registered ([`super::super::core_ram`], rule R1).
//!
//! **Tier A, for the reviewer.** One [`ErrorLog`] owns our end of the pipe,
//! made non-blocking. A thread drains it all the time, so RetroArch never
//! blocks on it; [`ErrorLog::barrier`] drains it on the caller's thread until
//! it is empty. Both read under one lock and finish handling what they read
//! before they let go.
//!
//! **Order.** RetroArch flushes every log line to standard error before the
//! same thread writes the reply that follows it. So once a reply has been
//! received, everything logged before it is in the pipe, and a barrier sees
//! it. Arrival times of the two pipes are never compared.
//!
//! It never stops counting and keeps only registration lines (and the first
//! 64 KiB, for diagnostics after the end, as before). It fails closed
//! ([`Seen::closed`]) when the pipe ends or errors, when a line is longer
//! than [`MAX_LOG_LINE`], and when a barrier cannot empty the pipe within
//! [`BARRIER_BYTES`] or [`BARRIER_TIME`].

use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::cheat_finder::core_ram::{LogLine, MAX_ROWS, Row, read_log_line};

/// The longest log line that is read.
pub const MAX_LOG_LINE: usize = 8 * 1024;
/// The most one barrier reads before it calls the log a flood.
pub const BARRIER_BYTES: usize = 8 * 1024 * 1024;
/// The longest one barrier may take.
pub const BARRIER_TIME: Duration = Duration::from_millis(500);

/// What the log has said about registered memory so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    /// Every line that mentions a registration, readable or not.
    pub lines: u64,
    /// The first readable rows, at most [`MAX_ROWS`] + 1.
    pub rows: Vec<Row>,
    /// At least one of the lines was not in RetroArch's form.
    pub unreadable: bool,
    /// Why the log can no longer be relied on.
    pub closed: Option<String>,
}

impl Seen {
    fn close(&mut self, why: &str) {
        if self.closed.is_none() {
            self.closed = Some(why.to_string());
        }
    }
}

struct Inner {
    pipe: std::fs::File,
    line: Vec<u8>,
    overlong: bool,
    seen: Seen,
    kept: Vec<u8>,
    keep: usize,
    ended: bool,
}

impl Inner {
    /// Takes one chunk off the pipe. `None`: empty now (or ended).
    fn step(&mut self) -> Option<usize> {
        if self.ended {
            return None;
        }
        let mut chunk = [0u8; 64 * 1024];
        match self.pipe.read(&mut chunk) {
            Ok(0) => {
                self.ended = true;
                self.seen.close("RetroArch's log ended");
                None
            }
            Ok(n) => {
                self.take(&chunk[..n]);
                Some(n)
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Some(0),
            Err(e) => {
                self.ended = true;
                self.seen
                    .close(&format!("RetroArch's log could not be read: {e}"));
                None
            }
        }
    }

    fn take(&mut self, bytes: &[u8]) {
        let room = self.keep.saturating_sub(self.kept.len());
        self.kept.extend_from_slice(&bytes[..bytes.len().min(room)]);
        for &byte in bytes {
            if byte == b'\n' {
                let line = std::mem::take(&mut self.line);
                if !std::mem::take(&mut self.overlong) {
                    self.line_done(&line);
                }
            } else if self.line.len() >= MAX_LOG_LINE {
                self.overlong = true;
                self.line.clear();
                self.seen.close("a line of RetroArch's log was too long");
            } else if !self.overlong {
                self.line.push(byte);
            }
        }
    }

    fn line_done(&mut self, line: &[u8]) {
        match read_log_line(line) {
            LogLine::Other => {}
            LogLine::Row(row) => {
                self.seen.lines += 1;
                if self.seen.rows.len() <= MAX_ROWS {
                    self.seen.rows.push(row);
                }
            }
            LogLine::Unreadable => {
                self.seen.lines += 1;
                self.seen.unreadable = true;
            }
        }
    }
}

/// The live log of one child. Cheap to clone; all clones share one state.
#[derive(Clone)]
pub struct ErrorLog(Arc<Mutex<Inner>>);

impl std::fmt::Debug for ErrorLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ErrorLog")
    }
}

impl ErrorLog {
    /// Takes our end of the pipe and makes it non-blocking (the child's end
    /// is another open file and stays as it is). `keep`: bytes kept for
    /// diagnostics. Fails when it cannot be made non-blocking, since a
    /// barrier could then wait for ever.
    pub fn new(pipe: OwnedFd, keep: usize) -> std::io::Result<Self> {
        // SAFETY: fcntl on a descriptor we own, for the whole call.
        let ok = unsafe {
            let flags = libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL);
            flags >= 0
                && libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
        };
        if !ok {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(Arc::new(Mutex::new(Inner {
            pipe: pipe.into(),
            line: Vec::new(),
            overlong: false,
            seen: Seen::default(),
            kept: Vec::new(),
            keep,
            ended: false,
        }))))
    }

    /// The thread's work: drain until the pipe ends, then give what was kept.
    pub fn drain_to_end(&self) -> Vec<u8> {
        let fd = match self.0.lock() {
            Ok(inner) => inner.pipe.as_raw_fd(),
            Err(_) => return Vec::new(),
        };
        loop {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd; the descriptor lives as long as `self`.
            unsafe { libc::poll(&mut pfd, 1, -1) };
            let Ok(mut inner) = self.0.lock() else {
                return Vec::new();
            };
            // One pipe's worth, then let a waiting barrier in.
            for _ in 0..16 {
                if inner.step().is_none() {
                    break;
                }
            }
            if inner.ended {
                return std::mem::take(&mut inner.kept);
            }
        }
    }

    /// Empties the pipe and says what has been seen. Call it after the reply
    /// that must come after the lines of interest.
    pub fn barrier(&self) -> Seen {
        let Ok(mut inner) = self.0.lock() else {
            return Seen {
                closed: Some("RetroArch's log reader failed".into()),
                ..Seen::default()
            };
        };
        let deadline = Instant::now() + BARRIER_TIME;
        let mut read = 0;
        while let Some(n) = inner.step() {
            read += n;
            if read > BARRIER_BYTES || Instant::now() > deadline {
                inner.seen.close("RetroArch's log did not stop");
                break;
            }
        }
        // A line RetroArch has not finished is not yet a line: not counted,
        // and whatever it becomes is seen by the next barrier.
        inner.seen.clone()
    }
}
