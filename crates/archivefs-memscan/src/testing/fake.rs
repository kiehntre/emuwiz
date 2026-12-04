//! A scripted, in-memory backend with the failure modes the spike measured.

use std::collections::VecDeque;

use crate::backend::{
    BackendError, BackendReport, ContentIdentity, FrameBasis, FrameCount, MemoryBackend, ReadReply,
};
use crate::capability::{Capabilities, CapabilityStatus};
use crate::region::{ByteOrder, Region, RegionId};

/// A counter in RAM that the fake increments by one every frame (wrapping).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameCounter {
    pub address: u64,
    pub width: usize,
    pub order: ByteOrder,
}

/// A banked window: the region shows `banks[selected]`, and the selection
/// moves to the next bank every `switch_every` frames (0 = never).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankWindow {
    pub region: RegionId,
    pub banks: Vec<Vec<u8>>,
    pub selected: usize,
    pub switch_every: u64,
}

/// A misbehaviour injected into the next read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The reply names a different address.
    WrongEcho,
    /// The reply carries no bytes.
    EmptyReply,
    /// The reply carries one byte more than requested.
    Overlong,
    /// The request is refused.
    Refuse,
    Timeout,
}

#[derive(Debug, Clone)]
pub struct FakeBackend {
    regions: Vec<Region>,
    memory: Vec<Vec<u8>>,
    identity: ContentIdentity,
    capabilities: Capabilities,
    block_size: u64,
    report_frames: bool,
    frame_basis: FrameBasis,
    frame_epoch: u32,
    torn_reads: bool,
    pause_honoured: bool,
    paused: bool,
    frame: u64,
    counters: Vec<FrameCounter>,
    bank: Option<BankWindow>,
    scheduled: Vec<(u64, u64, Vec<u8>)>,
    faults: VecDeque<Fault>,
    reads: u64,
}

impl FakeBackend {
    /// A running backend with no regions, 2 KiB blocks and frame reporting on.
    pub fn new(identity: ContentIdentity) -> Self {
        let mut capabilities = Capabilities::untested();
        capabilities.scan = CapabilityStatus::Measured;
        capabilities.pause = CapabilityStatus::Measured;
        capabilities.frame_advance = CapabilityStatus::Measured;
        capabilities.write = CapabilityStatus::Unsupported;
        capabilities.freeze = CapabilityStatus::Unsupported;
        capabilities.savestate = CapabilityStatus::Unsupported;
        capabilities.export = CapabilityStatus::Unsupported;
        capabilities.debugger = CapabilityStatus::Unsupported;
        Self {
            regions: Vec::new(),
            memory: Vec::new(),
            identity,
            capabilities,
            block_size: 2048,
            report_frames: true,
            frame_basis: FrameBasis::Reported,
            frame_epoch: 0,
            torn_reads: false,
            pause_honoured: true,
            paused: false,
            frame: 0,
            counters: Vec::new(),
            bank: None,
            scheduled: Vec::new(),
            faults: VecDeque::new(),
            reads: 0,
        }
    }

    /// Adds a region. `bytes.len()` must equal `region.len`.
    pub fn with_region(mut self, region: Region, bytes: Vec<u8>) -> Self {
        assert_eq!(bytes.len() as u64, region.len, "fake region size mismatch");
        self.regions.push(region);
        self.memory.push(bytes);
        self
    }

    /// Replies stop at multiples of `block_size` from each region's start.
    pub fn with_block_size(mut self, block_size: u64) -> Self {
        assert!(block_size > 0);
        self.block_size = block_size;
        self
    }

    pub fn with_counter(mut self, counter: FrameCounter) -> Self {
        self.counters.push(counter);
        self
    }

    pub fn with_bank_window(mut self, window: BankWindow) -> Self {
        self.bank = Some(window);
        self.load_selected_bank();
        self
    }

    pub fn with_frame_reporting(mut self, on: bool) -> Self {
        self.report_frames = on;
        self
    }

    /// The basis reported with frame numbers (default: emulator-reported).
    pub fn with_frame_basis(mut self, basis: FrameBasis) -> Self {
        self.frame_basis = basis;
        self
    }

    /// While running, a frame passes in the middle of every read.
    pub fn with_torn_reads(mut self, on: bool) -> Self {
        self.torn_reads = on;
        self
    }

    /// `pause()` claims success but the game keeps running: a broken backend.
    pub fn ignoring_pause(mut self) -> Self {
        self.pause_honoured = false;
        self
    }

    pub fn with_capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Game logic changing memory (for example, a life lost).
    pub fn set_bytes(&mut self, addr: u64, bytes: &[u8]) {
        for (i, b) in bytes.iter().enumerate() {
            let a = addr + i as u64;
            let (idx, off) = self.locate(a).expect("set_bytes outside every fake region");
            self.memory[idx][off] = *b;
        }
    }

    /// Applies `bytes` at `addr` when the frame counter reaches `frame`.
    pub fn schedule(&mut self, frame: u64, addr: u64, bytes: Vec<u8>) {
        self.scheduled.push((frame, addr, bytes));
    }

    /// Lets `n` frames of game time pass, paused or not.
    pub fn advance_frames(&mut self, n: u64) {
        for _ in 0..n {
            self.step_frame();
        }
    }

    /// Starts a new frame-count epoch (as an adapter does after losing count).
    pub fn set_frame_epoch(&mut self, epoch: u32) {
        self.frame_epoch = epoch;
    }

    pub fn inject_fault(&mut self, fault: Fault) {
        self.faults.push_back(fault);
    }

    pub fn set_identity(&mut self, identity: ContentIdentity) {
        self.identity = identity;
    }

    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// Number of `read` calls served.
    pub fn reads(&self) -> u64 {
        self.reads
    }

    pub fn bytes_at(&self, addr: u64, len: usize) -> Option<Vec<u8>> {
        (0..len as u64)
            .map(|i| {
                self.locate(addr + i)
                    .map(|(idx, off)| self.memory[idx][off])
            })
            .collect()
    }

    fn locate(&self, addr: u64) -> Option<(usize, usize)> {
        self.regions.iter().enumerate().find_map(|(i, r)| {
            r.contains_range(addr, 1)
                .then(|| (i, (addr - r.start) as usize))
        })
    }

    fn load_selected_bank(&mut self) {
        let Some(window) = &self.bank else { return };
        let Some(idx) = self.regions.iter().position(|r| r.id == window.region) else {
            return;
        };
        let bank = &window.banks[window.selected];
        assert_eq!(bank.len(), self.memory[idx].len(), "bank size mismatch");
        self.memory[idx].copy_from_slice(bank);
    }

    fn step_frame(&mut self) {
        self.frame += 1;
        for c in self.counters.clone() {
            let Some(mut bytes) = self.bytes_at(c.address, c.width) else {
                continue;
            };
            if c.order == ByteOrder::Big {
                bytes.reverse();
            }
            // Little-endian increment with carry.
            for b in bytes.iter_mut() {
                let (v, carry) = b.overflowing_add(1);
                *b = v;
                if !carry {
                    break;
                }
            }
            if c.order == ByteOrder::Big {
                bytes.reverse();
            }
            self.set_bytes(c.address, &bytes);
        }
        if let Some(window) = &mut self.bank
            && window.switch_every > 0
            && self.frame.is_multiple_of(window.switch_every)
        {
            window.selected = (window.selected + 1) % window.banks.len();
            self.load_selected_bank();
        }
        let due: Vec<_> = self
            .scheduled
            .iter()
            .filter(|(f, _, _)| *f == self.frame)
            .cloned()
            .collect();
        for (_, addr, bytes) in due {
            self.set_bytes(addr, &bytes);
        }
    }
}

impl MemoryBackend for FakeBackend {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        Ok(BackendReport {
            frontend: "fake".into(),
            frontend_version: None,
            core: "fake".into(),
            system_label: None,
            identity: self.identity.clone(),
        })
    }

    fn regions(&self) -> &[Region] {
        &self.regions
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        Ok(self.identity.clone())
    }

    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        self.reads += 1;
        let fault = self.faults.pop_front();
        match fault {
            Some(Fault::Refuse) => return Err(BackendError::Refused("fault injected".into())),
            Some(Fault::Timeout) => return Err(BackendError::Timeout),
            _ => {}
        }
        let Some((idx, off)) = self.locate(addr) else {
            return Err(BackendError::Refused("no descriptor for address".into()));
        };
        let region_len = self.memory[idx].len() as u64;
        let block_end = ((off as u64 / self.block_size) + 1) * self.block_size;
        let n = (max_len as u64).min(block_end.min(region_len) - off as u64) as usize;
        let running = !self.paused;
        let mut bytes = Vec::with_capacity(n + 1);
        if running && self.torn_reads && n > 1 {
            let half = n / 2;
            bytes.extend_from_slice(&self.memory[idx][off..off + half]);
            self.step_frame();
            bytes.extend_from_slice(&self.memory[idx][off + half..off + n]);
        } else {
            if running {
                self.step_frame();
            }
            bytes.extend_from_slice(&self.memory[idx][off..off + n]);
        }
        let mut echoed_addr = addr;
        match fault {
            Some(Fault::WrongEcho) => echoed_addr = addr.wrapping_add(1),
            Some(Fault::EmptyReply) => bytes.clear(),
            Some(Fault::Overlong) => bytes.push(0),
            _ => {}
        }
        Ok(ReadReply { echoed_addr, bytes })
    }

    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        Ok(self.report_frames.then_some(FrameCount {
            value: self.frame,
            basis: self.frame_basis,
            epoch: self.frame_epoch,
        }))
    }

    fn is_paused(&mut self) -> Result<bool, BackendError> {
        if !self.pause_honoured {
            // A broken backend: says paused, keeps running.
            self.step_frame();
            return Ok(true);
        }
        Ok(self.paused)
    }

    fn pause(&mut self) -> Result<(), BackendError> {
        if self.pause_honoured {
            self.paused = true;
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), BackendError> {
        self.paused = false;
        Ok(())
    }

    fn frame_advance(&mut self) -> Result<(), BackendError> {
        self.step_frame();
        if self.pause_honoured {
            self.paused = true;
        }
        Ok(())
    }
}
