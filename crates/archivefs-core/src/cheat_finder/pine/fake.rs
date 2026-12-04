//! PCSX2's side of the PINE socket, for tests.

use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;

use super::*;

/// PCSX2's side of the socket, as measured: commands of one message run in
/// order; a read past the end of memory answers zeros and "done".
pub(crate) struct Fake {
    pub(crate) ram: Vec<u8>,
    pub(crate) inbox: Vec<u8>,
    pub(crate) outbox: VecDeque<u8>,
    pub(crate) sent: Vec<Vec<u8>>,
    pub(crate) running: bool,
    pub(crate) crc: &'static str,
    /// Bytes dropped from the end of every reply.
    pub(crate) cut: usize,
    /// Extra bytes claimed in the reply's length.
    pub(crate) lie: u32,
    /// Where a save-state request writes its file, and what it writes
    /// (`None`: the request is taken and no file appears).
    pub(crate) state: Option<(PathBuf, Vec<u8>)>,
    pub(crate) serial: &'static str,
    /// Writes are taken and answered but change nothing.
    pub(crate) deaf: bool,
}

impl Fake {
    pub(crate) fn new() -> Self {
        Fake {
            ram: vec![0; EE_RAM as usize],
            inbox: Vec::new(),
            outbox: VecDeque::new(),
            sent: Vec::new(),
            running: true,
            crc: "c19a374e",
            cut: 0,
            lie: 0,
            state: None,
            serial: "SCUS-97472",
            deaf: false,
        }
    }

    fn text(out: &mut Vec<u8>, text: &str) {
        out.extend_from_slice(&(text.len() as u32 + 1).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
        out.push(0);
    }

    fn answer(&mut self, body: &[u8]) {
        let mut out = Vec::new();
        let mut ok = true;
        let mut at = 0;
        while at < body.len() {
            let address = |at: usize| {
                u32::from_le_bytes([body[at + 1], body[at + 2], body[at + 3], body[at + 4]])
                    as usize
            };
            match body[at] {
                0x00 => {
                    out.push(self.ram.get(address(at)).copied().unwrap_or(0));
                    at += 5;
                }
                READ64 => {
                    for i in 0..8 {
                        out.push(self.ram.get(address(at) + i).copied().unwrap_or(0));
                    }
                    at += 5;
                }
                WRITE8 => {
                    let a = address(at);
                    if !self.deaf {
                        self.ram[a] = body[at + 5];
                    }
                    at += 6;
                }
                STATUS => {
                    out.extend_from_slice(&(if self.running { 0u32 } else { 2 }).to_le_bytes());
                    at += 1;
                }
                SAVE_STATE => {
                    if let Some((path, bytes)) = &self.state {
                        std::fs::write(path, bytes).unwrap();
                    }
                    at += 2;
                }
                command @ (VERSION | TITLE | ID | UUID | GAME_VERSION) => {
                    ok &= self.running || command == VERSION;
                    let (crc, serial) = (self.crc, self.serial);
                    Self::text(
                        &mut out,
                        match command {
                            VERSION => "PCSX2 v2.8.2",
                            TITLE => "Shadow of the Colossus",
                            ID => serial,
                            UUID => crc,
                            _ => "1.00",
                        },
                    );
                    at += 1;
                }
                other => panic!("a command PCSX2 was never to be sent: {other:#x}"),
            }
        }
        let mut reply = (out.len() as u32 + 5 + self.lie).to_le_bytes().to_vec();
        reply.push(if ok { 0 } else { 0xFF });
        if ok {
            reply.extend(out);
        }
        reply.truncate(reply.len() - self.cut.min(reply.len()));
        self.outbox.extend(reply);
    }
}

impl io::Write for Fake {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.inbox.extend_from_slice(bytes);
        while self.inbox.len() >= 4 {
            let total =
                u32::from_le_bytes([self.inbox[0], self.inbox[1], self.inbox[2], self.inbox[3]])
                    as usize;
            assert!(total <= MAX_REQUEST, "over PCSX2's message limit");
            if self.inbox.len() < total {
                break;
            }
            let message: Vec<u8> = self.inbox.drain(..total).collect();
            self.sent.push(message[4..].to_vec());
            self.answer(&message[4..]);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl io::Read for Fake {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if self.outbox.is_empty() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let n = into.len().min(self.outbox.len());
        for slot in &mut into[..n] {
            *slot = self.outbox.pop_front().unwrap();
        }
        Ok(n)
    }
}

/// A ZIP the way PCSX2 writes its states: members stored as Zstandard
/// streams (method 93), or plain (method 0).
pub(crate) fn state(members: &[(&str, u16, &[u8], u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, method, stored, plain_len) in members {
        let offset = out.len() as u32;
        let head = |signature: u32, extra: &[u8]| {
            let mut h = signature.to_le_bytes().to_vec();
            h.extend_from_slice(extra);
            h.extend_from_slice(&[20, 0, 0, 0]); // version needed, flags
            h.extend_from_slice(&method.to_le_bytes());
            h.extend_from_slice(&[0; 4]); // time, date
            h.extend_from_slice(&0u32.to_le_bytes()); // CRC (raw reads do not check it)
            h.extend_from_slice(&(stored.len() as u32).to_le_bytes());
            h.extend_from_slice(&plain_len.to_le_bytes());
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&[0, 0]); // extra length
            h
        };
        out.extend(head(0x0403_4b50, &[]));
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(stored);
        central.extend(head(0x0201_4b50, &[20, 0]));
        central.extend_from_slice(&[0; 10]); // comment length, disk, attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let start = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out
}

pub(crate) fn zstd(plain: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(plain, ruzstd::encoding::CompressionLevel::Fastest)
}

/// A whole state file holding `memory` as PCSX2 would store it.
pub(crate) fn state_with(memory: &[u8]) -> Vec<u8> {
    let stored = zstd(memory);
    state(&[
        ("PCSX2 Savestate Version.id", 0, &[0; 4], 4),
        ("eeMemory.bin", 93, &stored, memory.len() as u32),
    ])
}
