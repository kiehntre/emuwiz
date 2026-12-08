//! The Cheat Finder's view of an original Xbox game running in xemu:
//! search only. Reads go through the machine monitor (`xemu_qmp`), which
//! copies physical RAM into a file in the Finder's own folder; nothing here
//! writes guest memory. Measured on xemu with a real game, 2026-12-04.
//!
//! What a person must be told, and is (see `FRAME_NOTE`): xemu reports no
//! frame number and cannot step one frame, so a search compares the game
//! between a pause and the next, not frame by frame.
//!
//! The game is identified from the running machine: the XBE header the
//! kernel loaded (virtual 0x10000) carries the title's certificate. A game
//! other than the one EmuWiz verified refuses.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use archivefs_memscan::{
    Attr, BackendError, BackendReport, BankIdentity, ByteOrder, Capabilities, CapabilityStatus,
    ContentIdentity, FrameCount, MemoryBackend, MemoryDomain, MemoryKind, Provenance, ReadReply,
    Region, RegionId, Writability,
};

use super::xemu_qmp::Qmp;

/// RAM of a retail console.
pub const RETAIL_RAM: u64 = 64 * 1024 * 1024;
/// RAM of an upgraded or development console (xemu's 128 MiB setting).
pub const UPGRADED_RAM: u64 = 128 * 1024 * 1024;
/// The most one read returns.
pub const MAX_READ: usize = 8 * 1024 * 1024;
/// The most one monitor `pmemsave` is asked for. Stock xemu 0.8.136 stops
/// answering, intermittently, after a save of 256 KiB or more, paused or
/// running (measured 2026-12-06: 1 MiB and 8 MiB saves froze it within the
/// first whole-memory reads; 64 KiB saves read all 64 MiB 70 times without
/// a stall). Larger reads are made of saves of this size.
pub const SAVE_PIECE: usize = 64 * 1024;

/// Shown with every search on this backend.
pub const FRAME_NOTE: &str = "xemu does not report frames and cannot step one frame at a time, \
                              so searches compare the game between one pause and the next";

/// One page: an XBE header and its certificate are read as one.
pub const PAGE: usize = 4096;
/// Where the kernel loads a game's XBE, as its header states.
const XBE_BASE: u32 = 0x0001_0000;
const XBE_MAGIC: &[u8; 4] = b"XBEH";
const XBE_BASE_AT: usize = 0x104;
const XBE_CERTIFICATE_AT: usize = 0x118;
const CERTIFICATE_TITLE_ID: usize = 0x08;
const CERTIFICATE_TITLE_NAME: usize = 0x0c;
const CERTIFICATE_TITLE_NAME_LEN: usize = 80;

/// The game a running machine holds, read from its XBE certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningTitle {
    pub title_id: u32,
    pub title_name: String,
}

/// A running xemu, reached over its monitor.
pub struct XemuBackend<S: Read + Write> {
    qmp: Qmp<S>,
    folder: PathBuf,
    expected_title_id: u32,
    regions: Vec<Region>,
    capabilities: Capabilities,
    reads: u64,
    /// Where the running game's XBE header was last found (physical).
    title_at: Option<u64>,
}

impl<S: Read + Write> XemuBackend<S> {
    /// `folder`: the Finder's own folder, which the emulator can write.
    /// `ram`: `RETAIL_RAM` or `UPGRADED_RAM`, as the machine is configured.
    /// `expected_title_id`: the title EmuWiz verified for the game started.
    pub fn new(
        qmp: Qmp<S>,
        folder: &Path,
        ram: u64,
        expected_title_id: u32,
    ) -> Result<Self, BackendError> {
        if ram != RETAIL_RAM && ram != UPGRADED_RAM {
            return Err(BackendError::Refused(format!(
                "{} MiB is not an Xbox memory size",
                ram / (1024 * 1024)
            )));
        }
        let region = Region {
            id: RegionId(0),
            start: 0,
            len: ram,
            domain: Attr::new(MemoryDomain::SystemRam, Provenance::Measured),
            bank: Attr::new(BankIdentity::Fixed, Provenance::Measured),
            kind: Attr::new(MemoryKind::Ram, Provenance::Measured),
            byte_order: Attr::new(ByteOrder::Little, Provenance::Source),
            writable: Attr::new(Writability::Unknown, Provenance::NotReported),
            block_size: Some(MAX_READ as u64),
        };
        Ok(Self {
            qmp,
            folder: folder.to_path_buf(),
            expected_title_id,
            regions: vec![region],
            capabilities: Capabilities::untested(),
            reads: 0,
            title_at: None,
        })
    }

    /// The game in the machine right now. Every loaded XBE header found in
    /// RAM must name the same title; none, or two that differ, refuses.
    pub fn running_title(&mut self) -> Result<RunningTitle, BackendError> {
        let ram = self.regions[0].len;
        let mut found: Option<(u64, RunningTitle)> = None;
        let mut at = 0u64;
        while at < ram {
            let want = usize::try_from((ram - at).min(MAX_READ as u64)).unwrap_or(MAX_READ);
            let block = self.read_physical(at, want)?;
            for (n, page) in block.chunks_exact(PAGE).enumerate() {
                let Some(title) = title_in(page) else {
                    continue;
                };
                match &found {
                    Some((_, seen)) if seen.title_id != title.title_id => {
                        return Err(BackendError::Refused(format!(
                            "two different games are loaded ({:08X} and {:08X})",
                            seen.title_id, title.title_id
                        )));
                    }
                    Some(_) => {}
                    None => found = Some((at + (n * PAGE) as u64, title)),
                }
            }
            at += want as u64;
        }
        let (page, title) =
            found.ok_or_else(|| BackendError::Refused("no game is loaded in xemu yet".into()))?;
        self.title_at = Some(page);
        Ok(title)
    }

    /// Where the running game's XBE header was found by the last look
    /// (physical address of its page); `None` before one.
    pub fn title_at(&self) -> Option<u64> {
        self.title_at
    }

    /// The title EmuWiz verified for the game started.
    pub fn expected_title_id(&self) -> u32 {
        self.expected_title_id
    }

    /// Asks xemu to close.
    pub fn quit(&mut self) -> Result<(), BackendError> {
        self.qmp.quit()
    }

    fn checked_title(&mut self) -> Result<RunningTitle, BackendError> {
        let title = self.running_title()?;
        if title.title_id != self.expected_title_id {
            return Err(BackendError::Refused(format!(
                "xemu is running {} ({:08X}), not the game that was started ({:08X})",
                title.title_name, title.title_id, self.expected_title_id
            )));
        }
        Ok(title)
    }

    /// Runs `work` with the machine paused, and leaves the machine as it was
    /// found. Memory is only ever read through the monitor this way: a read
    /// from a running machine can leave xemu not answering (stock 0.8.136,
    /// measured 2026-12-05 while a game was loading).
    fn held<T>(
        &mut self,
        work: impl FnOnce(&mut Self) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let was_paused = self.qmp.is_paused()?;
        if !was_paused {
            self.qmp.pause()?;
        }
        let done = work(self);
        if !was_paused {
            self.qmp.resume()?;
        }
        done
    }

    /// Exactly `len` bytes of physical RAM at `addr`, through a file of the
    /// Finder's own that is removed again.
    fn read_physical(&mut self, addr: u64, len: usize) -> Result<Vec<u8>, BackendError> {
        let end = addr.checked_add(len as u64);
        if len == 0 || end.is_none_or(|end| end > self.regions[0].len) {
            return Err(BackendError::Refused(format!(
                "{len} bytes at {addr:#x} are outside the console's memory"
            )));
        }
        let mut bytes = Vec::with_capacity(len);
        let mut at = addr;
        while bytes.len() < len {
            let piece = (len - bytes.len()).min(SAVE_PIECE);
            bytes.extend(self.save_piece(at, piece)?);
            at += piece as u64;
        }
        Ok(bytes)
    }

    /// One `pmemsave` of at most [`SAVE_PIECE`] bytes, through a file of
    /// the Finder's own that is removed again.
    fn save_piece(&mut self, addr: u64, len: usize) -> Result<Vec<u8>, BackendError> {
        self.reads += 1;
        let file = self.folder.join(format!("xemu-ram-{}.bin", self.reads));
        if std::fs::symlink_metadata(&file).is_ok() {
            return Err(BackendError::Refused(format!(
                "{} is already there",
                file.display()
            )));
        }
        let saved = self.qmp.save_physical(addr, len as u64, &file);
        let bytes = saved.and_then(|()| read_whole(&file, len));
        // Ours by name and folder, made a moment ago for this read.
        let _ = std::fs::remove_file(&file);
        bytes
    }
}

/// The file the emulator wrote: a plain file (never followed as a link) of
/// exactly `len` bytes.
fn read_whole(file: &Path, len: usize) -> Result<Vec<u8>, BackendError> {
    let transport = |e: std::io::Error| BackendError::Transport(format!("{}: {e}", file.display()));
    let mut open = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(file)
        .map_err(transport)?;
    let about = open.metadata().map_err(transport)?;
    if !about.is_file() || about.len() != len as u64 {
        return Err(BackendError::Protocol(format!(
            "xemu saved {} bytes where {len} were asked for",
            about.len()
        )));
    }
    let mut bytes = Vec::with_capacity(len);
    open.read_to_end(&mut bytes).map_err(transport)?;
    if bytes.len() != len {
        return Err(BackendError::Protocol(
            "the saved memory changed size while it was read".into(),
        ));
    }
    Ok(bytes)
}

/// The title a page names, if the page is the start of a loaded XBE whose
/// certificate lies within the same page.
pub(super) fn title_in(page: &[u8]) -> Option<RunningTitle> {
    let word = |at: usize| {
        let bytes = page.get(at..at + 4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    if page.get(..4)? != XBE_MAGIC || word(XBE_BASE_AT)? != XBE_BASE {
        return None;
    }
    let certificate = usize::try_from(word(XBE_CERTIFICATE_AT)?.checked_sub(XBE_BASE)?).ok()?;
    let title_id = word(certificate.checked_add(CERTIFICATE_TITLE_ID)?)?;
    let name_at = certificate.checked_add(CERTIFICATE_TITLE_NAME)?;
    let name = page.get(name_at..name_at.checked_add(CERTIFICATE_TITLE_NAME_LEN)?)?;
    let units: Vec<u16> = name
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    Some(RunningTitle {
        title_id,
        title_name: String::from_utf16_lossy(&units),
    })
}

impl<S: Read + Write> MemoryBackend for XemuBackend<S> {
    /// Identifies the game, refusing any other than the one started, and
    /// records what was seen to work: reading, and pausing (the machine is
    /// left as it was found).
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        let title = self.held(Self::checked_title)?;
        self.capabilities.scan = CapabilityStatus::Measured;
        self.capabilities.pause = CapabilityStatus::Measured;
        self.capabilities.frame_advance = CapabilityStatus::Unsupported;
        self.capabilities.freeze = CapabilityStatus::Unsupported;
        Ok(BackendReport {
            frontend: "xemu".into(),
            frontend_version: None,
            core: "xemu".into(),
            system_label: Some(format!("Xbox: {}", title.title_name)),
            identity: identity_of(&title),
        })
    }

    fn regions(&self) -> &[Region] {
        &self.regions
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        Ok(identity_of(&self.held(Self::checked_title)?))
    }

    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        let left = self.regions[0].len.saturating_sub(addr);
        let len = max_len
            .min(MAX_READ)
            .min(usize::try_from(left).unwrap_or(MAX_READ));
        Ok(ReadReply {
            echoed_addr: addr,
            bytes: self.held(|this| this.read_physical(addr, len))?,
        })
    }

    /// Not known: xemu reports none.
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        Ok(None)
    }

    fn is_paused(&mut self) -> Result<bool, BackendError> {
        self.qmp.is_paused()
    }

    fn pause(&mut self) -> Result<(), BackendError> {
        self.qmp.pause()
    }

    fn resume(&mut self) -> Result<(), BackendError> {
        self.qmp.resume()
    }

    fn frame_advance(&mut self) -> Result<(), BackendError> {
        Err(BackendError::Refused(FRAME_NOTE.into()))
    }
}

/// Identity is the title id alone: the name is for people.
fn identity_of(title: &RunningTitle) -> ContentIdentity {
    ContentIdentity {
        content_name: format!("{:08X}", title.title_id),
        content_crc32: None,
    }
}

#[cfg(test)]
pub(super) mod fake;
#[cfg(test)]
mod tests;
