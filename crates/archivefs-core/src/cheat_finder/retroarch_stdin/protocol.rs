//! RetroArch's stdin command protocol (1.21.0, `command.c`), parsed strictly.
//!
//! Replies are written by RetroArch to its standard output, which it shares
//! with whatever the core prints. A line is accepted as a reply only if it
//! matches the exact format RetroArch writes; anything else is not a reply.
//! A line that starts like a reply but deviates in any way is malformed and
//! is never interpreted.
//!
//! Formats (from the source):
//! - `READ_CORE_MEMORY <addr %x>` then either ` %02X` per byte, or
//!   ` -1 <message>`, then `\n`.
//! - `GET_STATUS PAUSED|PLAYING <system>,<basename>,crc32=<%lx>\n`, or
//!   `GET_STATUS CONTENTLESS` with **no** newline.
//! - `WRITE_CORE_MEMORY <addr %x> <count %u>\n` or `... -1 <message>\n`
//!   (parsed in [`crate::cheat_finder::write::parse_write`]; only a gated
//!   write batch sends one, never a [`Request`]).
//! - `READ_CORE_RAM <offset %x>` then ` %.2X` per byte or ` -1`, then `\n`
//!   (Stage A; parsed in [`crate::cheat_finder::core_ram::parse_ram`]).
//! - `VERSION` answers with the bare version number and `\n`.
//! - `PAUSE_TOGGLE`, `FRAMEADVANCE` and `QUIT` do not answer.

use crate::cheat_finder::core_ram::{RAM_PREFIX, RamRead};

/// The largest address the protocol can carry (`unsigned int`).
pub const MAX_ADDRESS: u64 = u32::MAX as u64;

/// The exact prefix of a contentless status, which RetroArch ends without a newline.
pub const CONTENTLESS: &str = "GET_STATUS CONTENTLESS";

const MEMORY_PREFIX: &str = "READ_CORE_MEMORY ";
const STATUS_PREFIX: &str = "GET_STATUS ";
const WRITE_PREFIX: &str = "WRITE_CORE_MEMORY ";
const LOAD_PREFIX: &str = "LOAD_STATE_SLOT ";

/// A command the adapter sends. There is deliberately no write, cheat,
/// save-state or load-state command here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Version,
    GetStatus,
    ReadCoreMemory {
        address: u32,
        len: u32,
    },
    /// Stage A: a checked read; it cannot leave the verified memory.
    ReadCoreRam(RamRead),
    PauseToggle,
    FrameAdvance,
    Quit,
    /// W4: save to the current slot (the session forces slot 0). No reply.
    SaveState,
    /// W4: load a slot. Its reply has no newline (measured, RetroArch
    /// 1.21.0) and is the same whether or not the load worked.
    LoadStateSlot(u32),
}

impl Request {
    /// The command line, newline-terminated.
    pub fn line(&self) -> String {
        match self {
            Self::Version => "VERSION\n".into(),
            Self::GetStatus => "GET_STATUS\n".into(),
            Self::ReadCoreMemory { address, len } => {
                format!("READ_CORE_MEMORY {address:x} {len}\n")
            }
            Self::ReadCoreRam(read) => read.line(),
            Self::PauseToggle => "PAUSE_TOGGLE\n".into(),
            Self::FrameAdvance => "FRAMEADVANCE\n".into(),
            Self::Quit => "QUIT\n".into(),
            Self::SaveState => "SAVE_STATE\n".into(),
            Self::LoadStateSlot(n) => format!("LOAD_STATE_SLOT {n}\n"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentStatus {
    pub paused: bool,
    /// The core's `system_id` (or library name) as reported. A label only.
    pub system: String,
    pub basename: String,
    pub crc32: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Contentless,
    Content(ContentStatus),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryReply {
    Bytes { address: u32, bytes: Vec<u8> },
    Refused { address: u32, message: String },
}

/// The result of offering one stdout line to a reply parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed<T> {
    /// The line is not this kind of reply.
    NotThisReply,
    Reply(T),
    /// The line starts like this reply but is not in RetroArch's format.
    Malformed(String),
}

/// True if `line` starts like any reply this adapter can receive.
pub fn looks_like_reply(line: &str) -> bool {
    line.starts_with(MEMORY_PREFIX)
        || line.starts_with(STATUS_PREFIX)
        || line.starts_with(WRITE_PREFIX)
        || line.starts_with(LOAD_PREFIX)
        || line.starts_with(RAM_PREFIX)
}

/// W4: the reply to `LOAD_STATE_SLOT <n>`, which RetroArch writes without a
/// newline, so the status sent right behind it arrives on the same line:
/// `LOAD_STATE_SLOT 0GET_STATUS PAUSED …` (measured, RetroArch 1.21.0).
/// Gives the slot and, when it is there, the status that followed. A line
/// with the slot alone (a later RetroArch that ends the reply) is accepted
/// too; the status then comes on the next line.
pub fn parse_load_then_status(line: &str) -> Parsed<(u32, Option<Status>)> {
    let Some(rest) = line.strip_prefix(LOAD_PREFIX) else {
        return Parsed::NotThisReply;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (n, tail) = rest.split_at(digits);
    let slot = match n {
        "" => None,
        "0" => Some(0),
        n if !n.starts_with('0') && n.len() <= 3 => n.parse().ok(),
        _ => None,
    };
    let Some(slot) = slot else {
        return Parsed::Malformed(format!("load reply without a slot: {}", clip(line)));
    };
    if tail.is_empty() {
        return Parsed::Reply((slot, None));
    }
    match parse_status(tail) {
        Parsed::Reply(status) => Parsed::Reply((slot, Some(status))),
        Parsed::Malformed(why) => Parsed::Malformed(why),
        Parsed::NotThisReply => Parsed::Malformed(format!(
            "load reply followed by something else: {}",
            clip(line)
        )),
    }
}

/// `%x`: lowercase hex, no prefix, no leading zeros (except a lone `0`), at most 8 digits.
fn parse_printf_hex(s: &str) -> Option<u32> {
    let valid = !s.is_empty()
        && s.len() <= 8
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && (s == "0" || !s.starts_with('0'));
    if valid {
        u32::from_str_radix(s, 16).ok()
    } else {
        None
    }
}

fn upper_hex_byte(pair: &[u8]) -> Option<u8> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    Some(digit(pair[0])? << 4 | digit(pair[1])?)
}

pub fn parse_memory(line: &str) -> Parsed<MemoryReply> {
    let Some(rest) = line.strip_prefix(MEMORY_PREFIX) else {
        return Parsed::NotThisReply;
    };
    let malformed = |why: &str| Parsed::Malformed(format!("{why}: {}", clip(line)));
    let (addr_text, tail) = match rest.find(' ') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let Some(address) = parse_printf_hex(addr_text) else {
        return malformed("address is not in RetroArch's format");
    };
    if let Some(message) = tail.strip_prefix(" -1 ") {
        if message.is_empty() || message.trim() != message {
            return malformed("refusal without a message");
        }
        return Parsed::Reply(MemoryReply::Refused {
            address,
            message: message.to_string(),
        });
    }
    let tail = tail.as_bytes();
    if tail.len() % 3 != 0 {
        return malformed("byte list has the wrong length");
    }
    let mut bytes = Vec::with_capacity(tail.len() / 3);
    for token in tail.chunks_exact(3) {
        if token[0] != b' ' {
            return malformed("byte list is not space-separated");
        }
        match upper_hex_byte(&token[1..]) {
            Some(b) => bytes.push(b),
            None => return malformed("byte is not two upper-case hex digits"),
        }
    }
    Parsed::Reply(MemoryReply::Bytes { address, bytes })
}

pub fn parse_status(line: &str) -> Parsed<Status> {
    if line == CONTENTLESS {
        return Parsed::Reply(Status::Contentless);
    }
    let Some(rest) = line.strip_prefix(STATUS_PREFIX) else {
        return Parsed::NotThisReply;
    };
    let malformed = |why: &str| Parsed::Malformed(format!("{why}: {}", clip(line)));
    let (paused, rest) = if let Some(r) = rest.strip_prefix("PAUSED ") {
        (true, r)
    } else if let Some(r) = rest.strip_prefix("PLAYING ") {
        (false, r)
    } else {
        return malformed("unknown state");
    };
    let Some((system, rest)) = rest.split_once(',') else {
        return malformed("no system field");
    };
    let Some((basename, crc)) = rest.rsplit_once(",crc32=") else {
        return malformed("no crc32 field");
    };
    let Some(crc32) = parse_printf_hex(crc) else {
        return malformed("crc32 is not in RetroArch's format");
    };
    if basename.is_empty() {
        return malformed("empty content name");
    }
    Parsed::Reply(Status::Content(ContentStatus {
        paused,
        system: system.to_string(),
        basename: basename.to_string(),
        crc32,
    }))
}

/// A bare version number such as `1.21.0`: digits and single dots only.
pub fn parse_version(line: &str) -> Option<String> {
    let parts: Vec<&str> = line.split('.').collect();
    let ok = (2..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| line.to_string())
}

/// At most 120 characters of a line, for messages.
pub fn clip(line: &str) -> String {
    let mut out: String = line.chars().take(120).collect();
    if out.len() < line.len() {
        out.push('…');
    }
    out
}
