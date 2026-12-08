//! The Cheat Finder's view of an Xbox 360 game running in Xenia: search
//! only, through an interface Xenia already has. Xenia keeps the guest's
//! memory in a shared-memory file of its own (`xenia_memory_<n>`); reading
//! that file is reading the game's memory. No debugger and no access to the
//! process is involved. Measured on Xenia Canary (Linux build dd858e234)
//! with a real game, 2026-12-04.
//!
//! In the file, an offset below 4 GiB is that guest address, and the
//! console's 512 MiB of physical memory starts at 4 GiB; a game sees that
//! memory at 0xA0000000, which is how it is addressed here. The file is
//! sparse, and only the parts that hold data are regions.
//!
//! Xenia has no pause that can be asked for from outside. The session
//! stops and continues its own Xenia process instead (`Halt`), which was
//! seen to hold memory still; a person is told so (`PAUSE_NOTE`). Xenia
//! reports no frame number.
//!
//! The game is identified by the title id Xenia states in its own log. A
//! game other than the one EmuWiz verified refuses.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;

use archivefs_memscan::{
    Attr, BackendError, BackendReport, BankIdentity, ByteOrder, Capabilities, CapabilityStatus,
    ContentIdentity, FrameCount, MemoryBackend, MemoryDomain, MemoryKind, Provenance, ReadReply,
    Region, RegionId, Writability,
};

/// The most one read returns.
pub const MAX_READ: usize = 8 * 1024 * 1024;
/// Shown with every search on this backend.
pub const PAUSE_NOTE: &str = "Xenia cannot be paused from outside and does not report frames, so \
                              EmuWiz holds the whole emulator still while it reads, and searches \
                              compare the game between one hold and the next";

const GIB4: u64 = 0x1_0000_0000;
/// Where a game sees the console's physical memory.
const PHYSICAL_AT: u64 = 0xA000_0000;
const PHYSICAL_LEN: u64 = 512 * 1024 * 1024;
/// More parts than this is not the file measured.
const MAX_REGIONS: usize = 4096;
const TITLE_LINE: &str = "Title ID: ";

/// Holding the session's own Xenia process still, and letting it go.
pub trait Halt {
    fn hold(&mut self) -> Result<(), BackendError>;
    fn release(&mut self) -> Result<(), BackendError>;
}

/// A running Xenia, through its memory file.
pub struct XeniaBackend<H: Halt> {
    memory: File,
    halt: H,
    held: bool,
    expected_title_id: u32,
    title_id: u32,
    regions: Vec<Region>,
    capabilities: Capabilities,
}

impl<H: Halt> XeniaBackend<H> {
    /// `memory`: Xenia's memory file, opened by the session for reading.
    /// `log`: what Xenia has written to its log so far.
    /// `expected_title_id`: the title EmuWiz verified for the game started.
    pub fn new(
        memory: File,
        halt: H,
        log: &str,
        expected_title_id: u32,
    ) -> Result<Self, BackendError> {
        let title_id = title_in(log).ok_or_else(|| {
            BackendError::Refused("Xenia has not said which game is running".into())
        })?;
        if title_id != expected_title_id {
            return Err(BackendError::Refused(format!(
                "Xenia is running title {title_id:08X}, not {expected_title_id:08X}"
            )));
        }
        Ok(Self {
            memory,
            halt,
            held: false,
            expected_title_id,
            title_id,
            regions: Vec::new(),
            capabilities: Capabilities::untested(),
        })
    }

    /// The parts of the file that hold data now, as guest addresses.
    fn find_regions(&self) -> Result<Vec<Region>, BackendError> {
        let mut regions = Vec::new();
        for (start, end) in data_extents(&self.memory, GIB4 + PHYSICAL_LEN)? {
            // Below 4 GiB only what lies under the physical view is kept:
            // above it the same memory appears again.
            let (start, end) = if start >= GIB4 {
                (start - GIB4 + PHYSICAL_AT, end - GIB4 + PHYSICAL_AT)
            } else if start < PHYSICAL_AT {
                (start, end.min(PHYSICAL_AT))
            } else {
                continue;
            };
            if regions.len() >= MAX_REGIONS {
                return Err(BackendError::Protocol(
                    "Xenia's memory is in more parts than expected".into(),
                ));
            }
            let id = RegionId(u32::try_from(regions.len()).unwrap_or(u32::MAX));
            regions.push(Region {
                id,
                start,
                len: end - start,
                domain: Attr::new(MemoryDomain::SystemRam, Provenance::Measured),
                bank: Attr::new(BankIdentity::Fixed, Provenance::Measured),
                kind: Attr::new(MemoryKind::Ram, Provenance::Measured),
                byte_order: Attr::new(ByteOrder::Big, Provenance::Source),
                writable: Attr::new(Writability::Unknown, Provenance::NotReported),
                block_size: Some(MAX_READ as u64),
            });
        }
        if regions.is_empty() {
            return Err(BackendError::Refused(
                "Xenia's memory holds nothing yet".into(),
            ));
        }
        Ok(regions)
    }
}

/// Where in the file a guest address is.
fn file_offset(addr: u64) -> Option<u64> {
    match addr {
        a if a < PHYSICAL_AT => Some(a),
        a if a < PHYSICAL_AT + PHYSICAL_LEN => Some(a - PHYSICAL_AT + GIB4),
        _ => None,
    }
}

/// The title id in Xenia's log (`Title ID: 58411252`), the last one stated.
fn title_in(log: &str) -> Option<u32> {
    log.lines().rev().find_map(|line| {
        let hex = line.split(TITLE_LINE).nth(1)?.trim();
        (hex.len() == 8).then(|| u32::from_str_radix(hex, 16).ok())?
    })
}

/// The file's data, as `(start, end)` offsets below `limit`.
fn data_extents(file: &File, limit: u64) -> Result<Vec<(u64, u64)>, BackendError> {
    let seek = |from: u64, whence| {
        let from = libc::off_t::try_from(from).ok()?;
        // SAFETY: lseek on a descriptor this function borrows; no memory
        // is passed.
        let at = unsafe { libc::lseek(file.as_raw_fd(), from, whence) };
        u64::try_from(at).ok()
    };
    let mut extents = Vec::new();
    let mut at = 0;
    while at < limit {
        // No more data is how the end is told.
        let Some(start) = seek(at, libc::SEEK_DATA).filter(|start| *start < limit) else {
            break;
        };
        let end = seek(start, libc::SEEK_HOLE)
            .filter(|end| *end > start)
            .ok_or_else(|| BackendError::Transport("Xenia's memory file changed size".into()))?
            .min(limit);
        extents.push((start, end));
        if extents.len() > MAX_REGIONS {
            break;
        }
        at = end;
    }
    Ok(extents)
}

impl<H: Halt> MemoryBackend for XeniaBackend<H> {
    /// Holds Xenia, lists the memory that holds data, and lets it go if it
    /// was running.
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        let was_held = self.held;
        self.pause()?;
        let regions = self.find_regions();
        if !was_held {
            self.resume()?;
        }
        self.regions = regions?;
        self.capabilities.scan = CapabilityStatus::Measured;
        self.capabilities.pause = CapabilityStatus::Measured;
        self.capabilities.frame_advance = CapabilityStatus::Unsupported;
        self.capabilities.freeze = CapabilityStatus::Unsupported;
        Ok(BackendReport {
            frontend: "Xenia".into(),
            frontend_version: None,
            core: "Xenia".into(),
            system_label: Some("Xbox 360".into()),
            identity: self.identity()?,
        })
    }

    fn regions(&self) -> &[Region] {
        &self.regions
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        debug_assert_eq!(self.title_id, self.expected_title_id);
        Ok(ContentIdentity {
            content_name: format!("{:08X}", self.title_id),
            content_crc32: None,
        })
    }

    /// Reads inside one region only; a part of the file that holds no data
    /// is never read.
    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        let region = self
            .regions
            .iter()
            .find(|region| addr >= region.start && addr - region.start < region.len)
            .ok_or_else(|| {
                BackendError::Refused(format!("{addr:#x} is not in the game's memory"))
            })?;
        let left = region.len - (addr - region.start);
        let len = max_len
            .min(MAX_READ)
            .min(usize::try_from(left).unwrap_or(MAX_READ));
        let offset = file_offset(addr)
            .ok_or_else(|| BackendError::Refused(format!("{addr:#x} is out of range")))?;
        let mut bytes = vec![0u8; len];
        self.memory
            .read_exact_at(&mut bytes, offset)
            .map_err(|e| BackendError::Transport(e.to_string()))?;
        Ok(ReadReply {
            echoed_addr: addr,
            bytes,
        })
    }

    /// Not known: Xenia reports none.
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        Ok(None)
    }

    fn is_paused(&mut self) -> Result<bool, BackendError> {
        Ok(self.held)
    }

    fn pause(&mut self) -> Result<(), BackendError> {
        self.halt.hold()?;
        self.held = true;
        Ok(())
    }

    fn resume(&mut self) -> Result<(), BackendError> {
        self.halt.release()?;
        self.held = false;
        Ok(())
    }

    fn frame_advance(&mut self) -> Result<(), BackendError> {
        Err(BackendError::Refused(PAUSE_NOTE.into()))
    }
}

#[cfg(test)]
mod tests;
