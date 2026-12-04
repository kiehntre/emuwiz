//! Structure-only trace replay.
//!
//! A trace records what a real backend's memory map *looked like* during the
//! spike: where its blocks start and end, how many frames pass per read while
//! running, how long a reply takes, and where per-frame counters were found.
//! It never records memory contents. Every byte the replay backend serves is
//! produced by [`synthetic_byte`], so no ROM, BIOS or game data is involved.
//!
//! Format (one directive per line, `#` starts a comment, numbers are decimal
//! or `0x` hex):
//!
//! ```text
//! name <text>
//! identity <content-name> <crc32-hex>
//! block <start> <len>                 # one per backend block, any order
//! running_frames_per_read <n>         # frames that pass per read while running
//! reply_us <n>                        # measured mean time per reply
//! counter <addr> <width> <le|be>      # a per-frame +1 counter seen at addr
//! ```
//!
//! Adjacent blocks form one [`Region`]. Region attributes other than the
//! address range are `Unknown` / `NotReported`: a trace does not know them.

use std::fmt;

use crate::backend::{
    BackendError, BackendReport, ContentIdentity, FrameBasis, FrameCount, MemoryBackend, ReadReply,
};
use crate::capability::{Capabilities, CapabilityStatus};
use crate::region::{ByteOrder, Region, RegionId};

/// The synthetic value served at `addr`. Deterministic, unrelated to any
/// real memory.
pub const fn synthetic_byte(addr: u64) -> u8 {
    let mut x = addr.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (x >> 56) as u8
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceCounter {
    pub address: u64,
    pub width: usize,
    pub order: ByteOrder,
}

/// A parsed structure-only trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trace {
    pub name: String,
    pub identity: ContentIdentity,
    /// `(start, len)`, sorted by start, non-overlapping.
    pub blocks: Vec<(u64, u64)>,
    pub running_frames_per_read: u64,
    pub reply_us: u64,
    pub counters: Vec<TraceCounter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for TraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "trace line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for TraceError {}

fn number(s: &str, line: usize) -> Result<u64, TraceError> {
    let parsed = match s.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => s.parse(),
    };
    parsed.map_err(|_| TraceError {
        line,
        message: format!("not a number: {s}"),
    })
}

impl Trace {
    pub fn parse(text: &str) -> Result<Self, TraceError> {
        let mut trace = Trace {
            name: String::new(),
            identity: ContentIdentity {
                content_name: String::new(),
                content_crc32: None,
            },
            blocks: Vec::new(),
            running_frames_per_read: 1,
            reply_us: 0,
            counters: Vec::new(),
        };
        for (i, raw) in text.lines().enumerate() {
            let line = i + 1;
            let content = raw.split('#').next().unwrap_or("").trim();
            if content.is_empty() {
                continue;
            }
            let fields: Vec<&str> = content.split_whitespace().collect();
            let err = |message: &str| TraceError {
                line,
                message: message.to_string(),
            };
            match fields.as_slice() {
                ["name", rest @ ..] if !rest.is_empty() => trace.name = rest.join(" "),
                ["identity", name, crc] => {
                    let crc = u32::from_str_radix(crc, 16).map_err(|_| err("bad crc32"))?;
                    trace.identity = ContentIdentity {
                        content_name: (*name).to_string(),
                        content_crc32: Some(crc),
                    };
                }
                ["block", start, len] => {
                    let (start, len) = (number(start, line)?, number(len, line)?);
                    if len == 0 || start.checked_add(len).is_none() {
                        return Err(err("empty or overflowing block"));
                    }
                    trace.blocks.push((start, len));
                }
                ["running_frames_per_read", n] => trace.running_frames_per_read = number(n, line)?,
                ["reply_us", n] => trace.reply_us = number(n, line)?,
                ["counter", addr, width, order] => {
                    let width = number(width, line)? as usize;
                    if !matches!(width, 1 | 2 | 4 | 8) {
                        return Err(err("counter width must be 1, 2, 4 or 8"));
                    }
                    let order = match *order {
                        "le" => ByteOrder::Little,
                        "be" => ByteOrder::Big,
                        _ => return Err(err("counter order must be le or be")),
                    };
                    trace.counters.push(TraceCounter {
                        address: number(addr, line)?,
                        width,
                        order,
                    });
                }
                _ => return Err(err(&format!("unknown directive: {content}"))),
            }
        }
        if trace.blocks.is_empty() {
            return Err(TraceError {
                line: 0,
                message: "a trace needs at least one block".into(),
            });
        }
        trace.blocks.sort_unstable();
        for pair in trace.blocks.windows(2) {
            if pair[0].0 + pair[0].1 > pair[1].0 {
                return Err(TraceError {
                    line: 0,
                    message: format!("blocks overlap at {:#x}", pair[1].0),
                });
            }
        }
        Ok(trace)
    }

    /// Adjacent blocks merged into regions, in address order.
    pub fn regions(&self) -> Vec<Region> {
        let mut out: Vec<Region> = Vec::new();
        for &(start, len) in &self.blocks {
            match out.last_mut() {
                Some(r) if r.start + r.len == start => {
                    r.len += len;
                    r.block_size = r.block_size.map(|b| b.max(len));
                }
                _ => {
                    let mut r = Region::unknown(RegionId(out.len() as u32), start, len);
                    r.block_size = Some(len);
                    out.push(r);
                }
            }
        }
        out
    }

    pub fn total_bytes(&self) -> u64 {
        self.blocks.iter().map(|b| b.1).sum()
    }
}

/// Serves a [`Trace`]: replies stop at the recorded block ends, unknown
/// addresses are refused as the real backend refused them, and every byte is
/// synthetic. Counters step once per frame from a synthetic start.
#[derive(Debug, Clone)]
pub struct ReplayBackend {
    trace: Trace,
    regions: Vec<Region>,
    capabilities: Capabilities,
    paused: bool,
    frame: u64,
    reads: u64,
    /// Simulated time spent in replies, from `reply_us`.
    elapsed_us: u64,
}

impl ReplayBackend {
    pub fn new(trace: Trace) -> Self {
        let mut capabilities = Capabilities::untested();
        capabilities.scan = CapabilityStatus::Measured;
        capabilities.pause = CapabilityStatus::Measured;
        capabilities.frame_advance = CapabilityStatus::Measured;
        capabilities.write = CapabilityStatus::Unsupported;
        capabilities.freeze = CapabilityStatus::Unsupported;
        capabilities.savestate = CapabilityStatus::Unsupported;
        capabilities.export = CapabilityStatus::Unsupported;
        capabilities.debugger = CapabilityStatus::Unsupported;
        let regions = trace.regions();
        Self {
            trace,
            regions,
            capabilities,
            paused: false,
            frame: 0,
            reads: 0,
            elapsed_us: 0,
        }
    }

    pub fn trace(&self) -> &Trace {
        &self.trace
    }

    pub fn reads(&self) -> u64 {
        self.reads
    }

    pub fn elapsed_us(&self) -> u64 {
        self.elapsed_us
    }

    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// Lets `n` frames pass.
    pub fn advance_frames(&mut self, n: u64) {
        self.frame += n;
    }

    fn byte(&self, addr: u64) -> u8 {
        for c in &self.trace.counters {
            if addr >= c.address && addr < c.address + c.width as u64 {
                let value = synthetic_counter_start(c.address).wrapping_add(self.frame);
                let index = (addr - c.address) as usize;
                let le = value.to_le_bytes();
                return match c.order {
                    ByteOrder::Big => le[c.width - 1 - index],
                    _ => le[index],
                };
            }
        }
        synthetic_byte(addr)
    }
}

const fn synthetic_counter_start(addr: u64) -> u64 {
    synthetic_byte(addr) as u64 * 7 + 3
}

impl MemoryBackend for ReplayBackend {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        Ok(BackendReport {
            frontend: "replay".into(),
            frontend_version: None,
            core: self.trace.name.clone(),
            system_label: None,
            identity: self.trace.identity.clone(),
        })
    }

    fn regions(&self) -> &[Region] {
        &self.regions
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        Ok(self.trace.identity.clone())
    }

    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        self.reads += 1;
        self.elapsed_us += self.trace.reply_us;
        let Some(&(start, len)) = self
            .trace
            .blocks
            .iter()
            .find(|(s, l)| addr >= *s && addr < s + l)
        else {
            return Err(BackendError::Refused("no descriptor for address".into()));
        };
        let n = (max_len as u64).min(start + len - addr);
        let bytes = (addr..addr + n).map(|a| self.byte(a)).collect();
        if !self.paused {
            self.frame += self.trace.running_frames_per_read;
        }
        Ok(ReadReply {
            echoed_addr: addr,
            bytes,
        })
    }

    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        Ok(Some(FrameCount {
            value: self.frame,
            basis: FrameBasis::Reported,
            epoch: 0,
        }))
    }

    fn is_paused(&mut self) -> Result<bool, BackendError> {
        Ok(self.paused)
    }

    fn pause(&mut self) -> Result<(), BackendError> {
        self.paused = true;
        Ok(())
    }

    fn resume(&mut self) -> Result<(), BackendError> {
        self.paused = false;
        Ok(())
    }

    fn frame_advance(&mut self) -> Result<(), BackendError> {
        self.frame += 1;
        self.paused = true;
        Ok(())
    }
}
