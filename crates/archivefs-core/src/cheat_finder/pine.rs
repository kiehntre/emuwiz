//! PINE client: the memory interface standalone PCSX2 offers on a local
//! socket when `EnablePINE` is set (measured on PCSX2 v2.8.2, CALIBURN
//! 2026-12-04, ledger `caliburn/FINDINGS.md`).
//!
//! A message is a little-endian `u32` length (itself included) followed by
//! commands; the reply is a length, one result byte (0 = done) and the
//! answers in order. Measured: all 32 MiB of main memory reads in about a
//! second with batched 64-bit reads; a written byte reads back and the game
//! carries on from it; the emulator names the running game (serial and
//! executable CRC).
//!
//! What the client holds itself to:
//! - **The memory size is pinned, never probed.** PCSX2 answers a read past
//!   the end of memory with zeros and "done", so every address is checked
//!   here against [`EE_RAM`] before anything is sent.
//! - Every reply's length is known before it arrives and must match
//!   exactly; a short, long, failed or late reply breaks the client for
//!   good, since a later reply could be taken for an earlier request's.
//! - Only the commands below are ever sent.

use std::io::{ErrorKind, Read, Write};

use archivefs_memscan::BackendError;

pub mod backend;
pub mod capture;
#[cfg(test)]
pub(crate) mod fake;
pub mod keep;
pub mod player;
pub mod pnach;
pub mod session;
pub mod work;

/// PlayStation 2 main memory: 32 MiB at address 0.
pub const EE_RAM: u32 = 0x200_0000;
/// PCSX2's own limits on one message and one reply.
pub const MAX_REQUEST: usize = 650_000;
pub const MAX_REPLY: usize = 450_000;
/// 64-bit reads per message: 250 KB out and 400 KB back, inside both limits.
pub const READS_PER_MESSAGE: usize = 50_000;
/// Longest text answer accepted (titles, serials, versions).
pub const MAX_TEXT: usize = 256;

const READ64: u8 = 0x03;
const WRITE8: u8 = 0x04;
const VERSION: u8 = 0x08;
const SAVE_STATE: u8 = 0x09;
const TITLE: u8 = 0x0B;
const ID: u8 = 0x0C;
const UUID: u8 = 0x0D;
const GAME_VERSION: u8 = 0x0E;
const STATUS: u8 = 0x0F;

/// What the emulator says it is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Paused,
    /// No game is running.
    Shutdown,
}

/// The running game, as the emulator names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    /// For example `PCSX2 v2.8.2`.
    pub emulator: String,
    pub title: String,
    /// For example `SCUS-97472`.
    pub serial: String,
    /// The executable's CRC, eight hex digits in upper case.
    pub crc: String,
    pub version: String,
}

/// One PINE connection. `S` is the socket, with its timeouts already set.
pub struct Pine<S> {
    stream: S,
    broken: bool,
}

impl<S: Read + Write> Pine<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            broken: false,
        }
    }

    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Sends `body` and returns the answers, which must be exactly
    /// `answer_len` bytes after a "done" result.
    fn call(&mut self, body: &[u8], answer_len: usize) -> Result<Vec<u8>, BackendError> {
        if self.broken {
            return Err(BackendError::Transport(
                "the connection to PCSX2 was closed after an earlier fault".into(),
            ));
        }
        let result = self.exchange(body, answer_len);
        if result.is_err() {
            self.broken = true;
        }
        result
    }

    fn exchange(&mut self, body: &[u8], answer_len: usize) -> Result<Vec<u8>, BackendError> {
        let total = body.len() + 4;
        if total > MAX_REQUEST || answer_len + 5 > MAX_REPLY {
            return Err(BackendError::Protocol(
                "a PINE message over the size limit".into(),
            ));
        }
        let mut message = Vec::with_capacity(total);
        message.extend_from_slice(&(total as u32).to_le_bytes());
        message.extend_from_slice(body);
        self.stream.write_all(&message).map_err(io_error)?;
        self.stream.flush().map_err(io_error)?;
        let mut head = [0u8; 5];
        self.stream.read_exact(&mut head).map_err(io_error)?;
        let said = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if head[4] != 0 {
            return Err(BackendError::Refused(
                "PCSX2 could not do this (is a game running?)".into(),
            ));
        }
        if said != answer_len + 5 {
            return Err(BackendError::Protocol(format!(
                "PCSX2 answered {said} bytes where {} were due",
                answer_len + 5
            )));
        }
        let mut answer = vec![0u8; answer_len];
        self.stream.read_exact(&mut answer).map_err(io_error)?;
        Ok(answer)
    }

    /// A text answer: its length is not known beforehand, so it is read in
    /// two steps, each checked.
    fn text(&mut self, command: u8) -> Result<String, BackendError> {
        if self.broken {
            return Err(BackendError::Transport(
                "the connection to PCSX2 was closed after an earlier fault".into(),
            ));
        }
        let result = self.text_exchange(command);
        if result.is_err() {
            self.broken = true;
        }
        result
    }

    fn text_exchange(&mut self, command: u8) -> Result<String, BackendError> {
        self.stream
            .write_all(&[5, 0, 0, 0, command])
            .map_err(io_error)?;
        self.stream.flush().map_err(io_error)?;
        let mut head = [0u8; 5];
        self.stream.read_exact(&mut head).map_err(io_error)?;
        let said = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if head[4] != 0 {
            return Err(BackendError::Refused(
                "PCSX2 could not name the game (is one running?)".into(),
            ));
        }
        let mut len = [0u8; 4];
        self.stream.read_exact(&mut len).map_err(io_error)?;
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_TEXT || said != 9 + len {
            return Err(BackendError::Protocol(
                "PCSX2's text answer has the wrong length".into(),
            ));
        }
        let mut bytes = vec![0u8; len];
        self.stream.read_exact(&mut bytes).map_err(io_error)?;
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        if bytes.iter().any(|b| b.is_ascii_control()) {
            return Err(BackendError::Protocol(
                "PCSX2's text answer has control characters".into(),
            ));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn status(&mut self) -> Result<Status, BackendError> {
        let answer = self.call(&[STATUS], 4)?;
        match u32::from_le_bytes([answer[0], answer[1], answer[2], answer[3]]) {
            0 => Ok(Status::Running),
            1 => Ok(Status::Paused),
            2 => Ok(Status::Shutdown),
            other => {
                self.broken = true;
                Err(BackendError::Protocol(format!(
                    "PCSX2 gave an unknown status ({other})"
                )))
            }
        }
    }

    /// The running game. Refused while no game runs.
    pub fn game(&mut self) -> Result<Game, BackendError> {
        let emulator = self.text(VERSION)?;
        let title = self.text(TITLE)?;
        let serial = self.text(ID)?;
        let crc = self.text(UUID)?.to_ascii_uppercase();
        let version = self.text(GAME_VERSION)?;
        if crc.len() != 8 || !crc.bytes().all(|b| b.is_ascii_hexdigit()) {
            self.broken = true;
            return Err(BackendError::Protocol(
                "PCSX2's game CRC is not eight hex digits".into(),
            ));
        }
        Ok(Game {
            emulator,
            title,
            serial,
            crc,
            version,
        })
    }

    /// `len` bytes of main memory at `address`, in memory order. Anything
    /// not wholly inside [`EE_RAM`] is refused here and never sent.
    pub fn read(&mut self, address: u32, len: u32) -> Result<Vec<u8>, BackendError> {
        let end = inside(address, len)?;
        let from = address & !7;
        let to = (end + 7) & !7; // EE_RAM is a multiple of 8, so `to` stays inside.
        let mut bytes = Vec::with_capacity((to - from) as usize);
        let mut at = from;
        while at < to {
            let count = (((to - at) / 8) as usize).min(READS_PER_MESSAGE);
            let mut body = Vec::with_capacity(count * 5);
            for i in 0..count as u32 {
                body.push(READ64);
                body.extend_from_slice(&(at + 8 * i).to_le_bytes());
            }
            bytes.extend(self.call(&body, count * 8)?);
            at += 8 * count as u32;
        }
        let skip = (address - from) as usize;
        Ok(bytes[skip..skip + len as usize].to_vec())
    }

    /// Writes `bytes` (memory order) at `address`, all in one message, and
    /// reads them back in the same message. `Ok(true)` only when the bytes
    /// read back are the bytes written. Anything not wholly inside
    /// [`EE_RAM`] is refused here and never sent. Whether a write is allowed
    /// at all is the write gate's decision, not this client's.
    pub fn write(&mut self, address: u32, bytes: &[u8]) -> Result<bool, BackendError> {
        if bytes.is_empty() || bytes.len() > 8 {
            return Err(BackendError::Refused("a value is 1 to 8 bytes".into()));
        }
        inside(address, bytes.len() as u32)?;
        // Byte writes, in address order, then the same bytes read back: the
        // emulator runs one message's commands together, in order.
        let mut body = Vec::with_capacity(bytes.len() * 11);
        for (i, byte) in bytes.iter().enumerate() {
            body.push(WRITE8);
            body.extend_from_slice(&(address + i as u32).to_le_bytes());
            body.push(*byte);
        }
        for i in 0..bytes.len() as u32 {
            body.push(0x00); // read 8 bits
            body.extend_from_slice(&(address + i).to_le_bytes());
        }
        let back = self.call(&body, bytes.len())?;
        Ok(back == bytes)
    }

    /// As [`write`](Self::write), and also returns the bytes that were
    /// there just before, read in the same message: `(before, arrived)`.
    pub fn write_with_before(
        &mut self,
        address: u32,
        bytes: &[u8],
    ) -> Result<(Vec<u8>, bool), BackendError> {
        if bytes.is_empty() || bytes.len() > 8 {
            return Err(BackendError::Refused("a value is 1 to 8 bytes".into()));
        }
        inside(address, bytes.len() as u32)?;
        let n = bytes.len() as u32;
        let mut body = Vec::with_capacity(bytes.len() * 16);
        let reads = |body: &mut Vec<u8>| {
            for i in 0..n {
                body.push(0x00); // read 8 bits
                body.extend_from_slice(&(address + i).to_le_bytes());
            }
        };
        reads(&mut body);
        for (i, byte) in bytes.iter().enumerate() {
            body.push(WRITE8);
            body.extend_from_slice(&(address + i as u32).to_le_bytes());
            body.push(*byte);
        }
        reads(&mut body);
        let answer = self.call(&body, bytes.len() * 2)?;
        let (before, back) = answer.split_at(bytes.len());
        Ok((before.to_vec(), back == bytes))
    }

    /// Asks PCSX2 to save a state into `slot` of its own save-state folder.
    /// The reply only says the request was taken; the file is the proof.
    pub fn save_state(&mut self, slot: u8) -> Result<(), BackendError> {
        self.call(&[SAVE_STATE, slot], 0).map(|_| ())
    }
}

/// The end of `address..address + len` when it lies wholly in main memory.
fn inside(address: u32, len: u32) -> Result<u32, BackendError> {
    match address.checked_add(len) {
        Some(end) if len > 0 && end <= EE_RAM => Ok(end),
        _ => Err(BackendError::Refused(
            "this address is outside the PlayStation 2's main memory".into(),
        )),
    }
}

fn io_error(error: std::io::Error) -> BackendError {
    match error.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => BackendError::Timeout,
        ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => {
            BackendError::NotRunning
        }
        _ => BackendError::Transport(error.to_string()),
    }
}

#[cfg(test)]
#[path = "pine/tests.rs"]
mod tests;
