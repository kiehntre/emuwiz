//! The command channel: requests written to RetroArch's stdin, replies read
//! from its stdout.
//!
//! A dedicated thread reads stdout **continuously** from the moment the
//! child starts, whether or not a reply is awaited, so RetroArch can never
//! block on a full pipe. Only lines that look like replies (or a bare
//! version number) are queued; everything else (core banners, log text) is
//! counted as noise with a small sample kept, so a chatty core cannot grow
//! memory. A line longer than [`MAX_LINE`] is discarded and counted. The
//! queue itself holds at most [`QUEUE_LIMIT`] lines; when it is full the
//! reader still drains, and drops (and counts) further reply-like lines.
//! Status replies carry no request identity, so after a drop a later reply
//! could be taken for the lost one: the first dropped line therefore breaks
//! the link, and every call after it fails.
//!
//! Strictness: a reply is matched against the one request it answers. A
//! malformed reply, a reply of the wrong kind or for the wrong address, a
//! timeout or a closed pipe breaks the link for good: after that a late
//! reply could be mistaken for a later request's, so nothing more is sent
//! and every call fails.

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use archivefs_memscan::BackendError;

use crate::cheat_finder::write::{Batch, BatchReplies, parse_write};

use super::protocol::{
    CONTENTLESS, MemoryReply, Parsed, Request, Status, clip, looks_like_reply, parse_memory,
    parse_status, parse_version,
};

/// Longest stdout line kept: a full `READ_CORE_MEMORY` reply for the largest
/// request (65,521 bytes at 3 characters each) plus its header, with room.
pub const MAX_LINE: usize = 256 * 1024;
const NOISE_SAMPLE: usize = 16;
/// Reply-like lines queued and not yet read.
pub const QUEUE_LIMIT: usize = 1024;

/// What was on stdout that was not a reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Noise {
    pub lines: u64,
    pub overlong: u64,
    pub unreadable: u64,
    /// Reply-like lines dropped because the queue was full.
    pub dropped: u64,
    /// The first few noise lines, clipped.
    pub sample: Vec<String>,
}

enum Event {
    Line(String),
    Closed,
}

/// Why the link breaks after a reply line was dropped.
pub const DROPPED_REPLY: &str = "a reply line was dropped because the reply queue was full, so later replies can no longer be matched to their requests";

fn record_noise(noise: &Mutex<Noise>, line: Option<&str>, overlong: bool) {
    let Ok(mut n) = noise.lock() else { return };
    match line {
        _ if overlong => n.overlong += 1,
        None => n.unreadable += 1,
        Some(text) => {
            n.lines += 1;
            if n.sample.len() < NOISE_SAMPLE {
                n.sample.push(clip(text));
            }
        }
    }
}

type Reader = (Receiver<Event>, Arc<Mutex<Noise>>, Arc<AtomicBool>);

fn reader_thread(stdout: impl Read + Send + 'static) -> Reader {
    let (tx, rx) = mpsc::sync_channel(QUEUE_LIMIT);
    let noise = Arc::new(Mutex::new(Noise::default()));
    let noise_out = Arc::clone(&noise);
    let dropped = Arc::new(AtomicBool::new(false));
    let dropped_out = Arc::clone(&dropped);
    thread::spawn(move || {
        let mut reader = BufReader::with_capacity(64 * 1024, stdout);
        let mut pending: Vec<u8> = Vec::new();
        let mut discarding = false;
        loop {
            let chunk = match reader.fill_buf() {
                Ok([]) | Err(_) => break,
                Ok(chunk) => chunk.to_vec(),
            };
            reader.consume(chunk.len());
            for byte in chunk {
                if byte == b'\n' {
                    if discarding {
                        discarding = false;
                    } else {
                        let line = std::mem::take(&mut pending);
                        deliver(&tx, &noise, &dropped, line);
                    }
                    continue;
                }
                if discarding {
                    continue;
                }
                pending.push(byte);
                if pending.len() > MAX_LINE {
                    pending.clear();
                    discarding = true;
                    record_noise(&noise, None, true);
                    continue;
                }
                // RetroArch ends a contentless status without a newline.
                if pending == CONTENTLESS.as_bytes() {
                    pending.clear();
                    queue(&tx, &noise, &dropped, CONTENTLESS.to_string());
                }
            }
        }
        // The pipe is closed, so blocking here cannot stall RetroArch.
        let _ = tx.send(Event::Closed);
    });
    (rx, noise_out, dropped_out)
}

/// Never blocks: a full queue drops the line, counts it, and marks the
/// link broken (see [`DROPPED_REPLY`]).
fn queue(tx: &SyncSender<Event>, noise: &Mutex<Noise>, dropped: &AtomicBool, line: String) {
    if let Err(TrySendError::Full(_)) = tx.try_send(Event::Line(line)) {
        dropped.store(true, Ordering::SeqCst);
        if let Ok(mut n) = noise.lock() {
            n.dropped += 1;
        }
    }
}

fn deliver(tx: &SyncSender<Event>, noise: &Mutex<Noise>, dropped: &AtomicBool, line: Vec<u8>) {
    match String::from_utf8(line) {
        Ok(text) if looks_like_reply(&text) || parse_version(&text).is_some() => {
            queue(tx, noise, dropped, text);
        }
        Ok(text) => record_noise(noise, Some(&text), false),
        Err(_) => record_noise(noise, None, false),
    }
}

/// What [`Link::exchange_batch`] got back.
#[derive(Debug)]
pub struct BatchExchange {
    /// The six parsed replies, or why the link stopped (it is then broken).
    pub replies: Result<BatchReplies, BackendError>,
    /// Every reply line received for the batch, in order, as evidence.
    pub raw: Vec<String>,
}

pub struct Link {
    writer: Box<dyn Write + Send>,
    events: Receiver<Event>,
    noise: Arc<Mutex<Noise>>,
    dropped: Arc<AtomicBool>,
    broken: Option<String>,
}

impl Link {
    /// Starts the stdout reader at once.
    pub fn new(writer: impl Write + Send + 'static, stdout: impl Read + Send + 'static) -> Self {
        let (events, noise, dropped) = reader_thread(stdout);
        Self {
            writer: Box::new(writer),
            events,
            noise,
            dropped,
            broken: None,
        }
    }

    pub fn noise(&self) -> Noise {
        self.noise.lock().map(|n| n.clone()).unwrap_or_default()
    }

    /// Why the link stopped being trusted, if it has.
    pub fn broken(&self) -> Option<&str> {
        self.broken.as_deref()
    }

    fn check(&mut self) -> Result<(), BackendError> {
        if self.broken.is_none() && self.dropped.load(Ordering::SeqCst) {
            self.broken = Some(DROPPED_REPLY.to_string());
        }
        match &self.broken {
            Some(why) => Err(BackendError::Protocol(format!(
                "the command channel is no longer trusted: {why}"
            ))),
            None => Ok(()),
        }
    }

    fn fail(&mut self, error: BackendError) -> BackendError {
        if self.broken.is_none() {
            self.broken = Some(error.to_string());
        }
        error
    }

    /// Writes the requests as one write and flushes.
    pub fn send(&mut self, requests: &[Request]) -> Result<(), BackendError> {
        self.check()?;
        let text: String = requests.iter().map(Request::line).collect();
        let result = self
            .writer
            .write_all(text.as_bytes())
            .and_then(|()| self.writer.flush());
        result.map_err(|e| self.fail(BackendError::Transport(e.to_string())))
    }

    /// Best effort, even on a broken link: used only to ask RetroArch to quit.
    pub fn send_quit(&mut self) {
        let _ = self
            .writer
            .write_all(Request::Quit.line().as_bytes())
            .and_then(|()| self.writer.flush());
    }

    /// The next reply line, skipping bare version lines unless `want_version`.
    fn next_reply(
        &mut self,
        deadline: Instant,
        mut on_version: impl FnMut(String),
    ) -> Result<String, BackendError> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let event = self.events.recv_timeout(remaining);
            // A drop may have happened while waiting, before this line.
            self.check()?;
            match event {
                Ok(Event::Line(line)) if !looks_like_reply(&line) => on_version(line),
                Ok(Event::Line(line)) => return Ok(line),
                Ok(Event::Closed) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.fail(BackendError::NotRunning));
                }
                Err(RecvTimeoutError::Timeout) => return Err(self.fail(BackendError::Timeout)),
            }
        }
    }

    fn expect<T>(
        &mut self,
        timeout: Duration,
        parse: fn(&str) -> Parsed<T>,
        on_version: impl FnMut(String),
    ) -> Result<T, BackendError> {
        self.check()?;
        let line = self.next_reply(Instant::now() + timeout, on_version)?;
        self.interpret(&line, parse)
    }

    fn interpret<T>(
        &mut self,
        line: &str,
        parse: fn(&str) -> Parsed<T>,
    ) -> Result<T, BackendError> {
        match parse(line) {
            Parsed::Reply(reply) => Ok(reply),
            Parsed::Malformed(why) => Err(self.fail(BackendError::Protocol(why))),
            Parsed::NotThisReply => Err(self.fail(BackendError::Protocol(format!(
                "a reply arrived out of order: {}",
                clip(line)
            )))),
        }
    }

    /// One reply of a batch before `deadline`, its raw line kept in `raw`.
    fn batch_reply<T>(
        &mut self,
        deadline: Instant,
        parse: fn(&str) -> Parsed<T>,
        raw: &mut Vec<String>,
    ) -> Result<T, BackendError> {
        self.check()?;
        let line = self.next_reply(deadline, |_| {})?;
        raw.push(line.clone());
        self.interpret(&line, parse)
    }

    /// Sends a gated write [`Batch`] as ONE pipe write (at most 4095 bytes,
    /// below the pipe's atomic size and RetroArch's one read per poll), then
    /// takes its six replies in order within one `timeout` (owner O1: 2 s).
    /// Nothing else is sent meanwhile: the link is `&mut`. Any failure marks
    /// the link broken for the rest of the session (a later batch cannot be
    /// sent), and the raw reply lines are kept for the evidence record.
    pub fn exchange_batch(&mut self, batch: &Batch, timeout: Duration) -> BatchExchange {
        let mut raw = Vec::new();
        let replies = self.exchange(batch, Instant::now() + timeout, &mut raw);
        BatchExchange { replies, raw }
    }

    fn exchange(
        &mut self,
        batch: &Batch,
        deadline: Instant,
        raw: &mut Vec<String>,
    ) -> Result<BatchReplies, BackendError> {
        self.check()?;
        let sent = self
            .writer
            .write_all(batch.text().as_bytes())
            .and_then(|()| self.writer.flush());
        sent.map_err(|e| self.fail(BackendError::Transport(e.to_string())))?;
        Ok(BatchReplies {
            status_before: self.batch_reply(deadline, parse_status, raw)?,
            canary: self.batch_reply(deadline, parse_memory, raw)?,
            pre_read: self.batch_reply(deadline, parse_memory, raw)?,
            write: self.batch_reply(deadline, parse_write, raw)?,
            read_back: self.batch_reply(deadline, parse_memory, raw)?,
            status_after: self.batch_reply(deadline, parse_status, raw)?,
        })
    }

    pub fn expect_status(&mut self, timeout: Duration) -> Result<Status, BackendError> {
        self.expect(timeout, parse_status, |_| {})
    }

    /// A status reply, also returning any bare version lines seen before it.
    pub fn expect_status_with_versions(
        &mut self,
        timeout: Duration,
    ) -> Result<(Status, Vec<String>), BackendError> {
        let mut versions = Vec::new();
        let status = self.expect(timeout, parse_status, |v| versions.push(v))?;
        Ok((status, versions))
    }

    /// A memory reply, which must answer `address`.
    pub fn expect_memory(
        &mut self,
        timeout: Duration,
        address: u32,
    ) -> Result<MemoryReply, BackendError> {
        let reply = self.expect(timeout, parse_memory, |_| {})?;
        let echoed = match &reply {
            MemoryReply::Bytes { address, .. } | MemoryReply::Refused { address, .. } => *address,
        };
        if echoed != address {
            return Err(self.fail(BackendError::Protocol(format!(
                "asked for {address:#x}, the reply was for {echoed:#x}"
            ))));
        }
        Ok(reply)
    }
}
