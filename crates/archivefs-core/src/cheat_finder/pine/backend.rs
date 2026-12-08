//! Standalone PCSX2 as a Cheat Finder memory backend.
//!
//! The engine searches memory that is held still. RetroArch holds it still
//! by pausing the game. PCSX2 cannot be paused from outside (measured), so
//! this backend holds a **memory capture** still instead: PCSX2 writes a
//! save state into the session's own scratch slot and the search reads the
//! 32 MiB of main memory from that file.
//!
//! **The game keeps running the whole time.** The engine's trait calls the
//! held-still condition "paused"; here it only ever means "a capture is
//! held". [`Capabilities::pause`] is `Unsupported`, and nothing shown to a
//! person may say the game is paused: the step is called Capture Memory.
//!
//! The capture slot is in the save-state folder of the session's own PCSX2
//! data folder, which the session created. The player's save states are in
//! another folder and are never read, replaced or listed.

use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use archivefs_memscan::{
    Attr, BackendError, BackendReport, BankIdentity, ByteOrder, Capabilities, CapabilityStatus,
    ContentIdentity, FrameCount, MemoryBackend, MemoryDomain, MemoryKind, Provenance, ReadReply,
    Region, RegionId, Writability,
};

use super::capture::ee_memory;
use super::{EE_RAM, Game, Pine, Status};

/// The save-state slot captures use. PCSX2's own slots are 1 to 10, and a
/// session may hold copies of the player's states in those; 255 is outside
/// them, so a capture can never replace one (measured: PINE takes any slot
/// 0 to 255 and names the file `<serial> (<CRC>).255.p2s`).
pub const CAPTURE_SLOT: u8 = 255;
/// How long PCSX2 may take to write a capture (measured: 0.2 to 0.4 s).
pub const CAPTURE_WAIT: Duration = Duration::from_secs(10);
const CAPTURE_POLL: Duration = Duration::from_millis(50);
/// Most a single live read returns.
pub const MAX_LIVE_READ: usize = 0x1_0000;

/// What a state file looked like, to tell a new capture from the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    inode: u64,
    len: u64,
    modified: (i64, i64),
}

fn seen(path: &Path) -> Option<Seen> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.is_file().then(|| Seen {
        inode: meta.ino(),
        len: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
    })
}

pub struct PineBackend<S> {
    pine: Pine<S>,
    /// The save-state folder of the session's own PCSX2 data folder.
    states: PathBuf,
    game: Game,
    regions: [Region; 1],
    capabilities: Capabilities,
    capture: Option<Vec<u8>>,
    wait: Duration,
}

impl<S: Read + Write> PineBackend<S> {
    /// Binds to the game PCSX2 is running now. `states` must be the
    /// save-state folder of the data folder this session gave PCSX2.
    pub fn connect(mut pine: Pine<S>, states: PathBuf) -> Result<Self, BackendError> {
        if pine.status()? == Status::Shutdown {
            return Err(BackendError::Refused(
                "PCSX2 is not running a game yet".into(),
            ));
        }
        let game = pine.game()?;
        // The serial becomes part of a file name PCSX2 chose; refuse one
        // that could leave the folder.
        if game.serial.is_empty()
            || !game
                .serial
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
            || game.serial.starts_with('.')
        {
            return Err(BackendError::Protocol(
                "PCSX2's game serial is not a plain disc code".into(),
            ));
        }
        let measured = |value| Attr::new(value, Provenance::Measured);
        let region = Region {
            id: RegionId(0),
            start: 0,
            len: u64::from(EE_RAM),
            domain: Attr::new(MemoryDomain::SystemRam, Provenance::Source),
            bank: Attr::new(BankIdentity::Fixed, Provenance::Source),
            kind: Attr::new(MemoryKind::Ram, Provenance::Source),
            byte_order: Attr::new(ByteOrder::Little, Provenance::Source),
            writable: measured(Writability::Yes),
            block_size: None,
        };
        Ok(Self {
            pine,
            states,
            game,
            regions: [region],
            capabilities: Capabilities {
                scan: CapabilityStatus::Measured,
                pause: CapabilityStatus::Unsupported,
                frame_advance: CapabilityStatus::Unsupported,
                savestate: CapabilityStatus::Measured,
                ..Capabilities::untested()
            },
            capture: None,
            wait: CAPTURE_WAIT,
        })
    }

    pub fn game(&self) -> &Game {
        &self.game
    }

    /// The live connection, for writes and their read-backs. A capture is
    /// never written to.
    pub fn pine(&mut self) -> &mut Pine<S> {
        &mut self.pine
    }

    pub fn holds_capture(&self) -> bool {
        self.capture.is_some()
    }

    /// The scratch slot's file, as PCSX2 names it.
    pub fn capture_path(&self) -> PathBuf {
        self.states.join(format!(
            "{} ({}).{CAPTURE_SLOT:02}.p2s",
            self.game.serial, self.game.crc
        ))
    }

    /// The game PCSX2 runs must still be the one this session bound.
    pub(crate) fn same_game(&mut self) -> Result<(), BackendError> {
        let now = self.pine.game()?;
        if now.serial != self.game.serial || now.crc != self.game.crc {
            self.capture = None;
            return Err(BackendError::Refused(
                "PCSX2 is now running another game".into(),
            ));
        }
        Ok(())
    }

    /// Takes a new memory capture and holds it. The game is not paused.
    pub fn capture_memory(&mut self) -> Result<(), BackendError> {
        self.capture = None;
        self.same_game()?;
        let path = self.capture_path();
        let before = seen(&path);
        self.pine.save_state(CAPTURE_SLOT)?;
        // PCSX2 writes under another name and renames, so a new inode or a
        // new time under the final name is a finished file.
        let deadline = Instant::now() + self.wait;
        loop {
            match seen(&path) {
                Some(now) if Some(now) != before => break,
                _ if Instant::now() >= deadline => {
                    return Err(BackendError::Timeout);
                }
                _ => std::thread::sleep(CAPTURE_POLL),
            }
        }
        let memory = ee_memory(&path).map_err(BackendError::Protocol)?;
        // A capture of another game's memory must never be searched as
        // this one's.
        self.same_game()?;
        self.capture = Some(memory);
        Ok(())
    }

    /// The running game's memory now, never the held capture (what a
    /// change is checked against). At most [`MAX_LIVE_READ`] bytes.
    pub fn read_live(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        if addr >= u64::from(EE_RAM) || max_len == 0 {
            return Err(BackendError::Refused(
                "this address is outside the PlayStation 2's main memory".into(),
            ));
        }
        let len = (max_len as u64)
            .min(u64::from(EE_RAM) - addr)
            .min(MAX_LIVE_READ as u64);
        Ok(ReadReply {
            echoed_addr: addr,
            bytes: self.pine.read(addr as u32, len as u32)?,
        })
    }

    #[cfg(test)]
    pub(crate) fn set_wait(&mut self, wait: Duration) {
        self.wait = wait;
    }
}

impl<S: Read + Write> MemoryBackend for PineBackend<S> {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        self.same_game()?;
        Ok(BackendReport {
            frontend: "PCSX2".into(),
            frontend_version: Some(self.game.emulator.clone()),
            core: "PCSX2".into(),
            system_label: Some("PlayStation 2".into()),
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
        self.same_game()?;
        Ok(ContentIdentity {
            content_name: self.game.serial.clone(),
            content_crc32: u32::from_str_radix(&self.game.crc, 16).ok(),
        })
    }

    /// From the held capture when there is one, otherwise from the running
    /// game. Outside main memory is refused either way.
    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        let outside = || {
            BackendError::Refused("this address is outside the PlayStation 2's main memory".into())
        };
        if addr >= u64::from(EE_RAM) || max_len == 0 {
            return Err(outside());
        }
        let len = (max_len as u64).min(u64::from(EE_RAM) - addr) as usize;
        let bytes = match &self.capture {
            Some(memory) => memory[addr as usize..addr as usize + len].to_vec(),
            None => {
                let len = len.min(MAX_LIVE_READ);
                self.pine.read(addr as u32, len as u32)?
            }
        };
        Ok(ReadReply {
            echoed_addr: addr,
            bytes,
        })
    }

    /// PCSX2 reports no frame number.
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        Ok(None)
    }

    /// The engine's "held still": true while a capture is held. It says
    /// nothing about the game, which keeps running.
    fn is_paused(&mut self) -> Result<bool, BackendError> {
        Ok(self.capture.is_some())
    }

    /// The engine's "hold memory still": takes a memory capture.
    fn pause(&mut self) -> Result<(), BackendError> {
        self.capture_memory()
    }

    /// Lets go of the capture; reads are live again.
    fn resume(&mut self) -> Result<(), BackendError> {
        self.capture = None;
        Ok(())
    }

    fn frame_advance(&mut self) -> Result<(), BackendError> {
        Err(BackendError::Refused(
            "PCSX2 cannot be stepped one frame from outside".into(),
        ))
    }
}

#[cfg(test)]
#[path = "backend_tests.rs"]
mod tests;
