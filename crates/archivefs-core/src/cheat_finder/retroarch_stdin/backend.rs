//! [`MemoryBackend`] over RetroArch's stdin command channel. Read-only.
//!
//! - **Memory map.** RetroArch does not publish its memory map over this
//!   channel, so it is discovered by reading (see [`DiscoveryPlan`]). Each
//!   discovered descriptor's end is where a reply came back shorter than
//!   asked. Every later read must return exactly
//!   `min(requested, descriptor end - address)` bytes; any other count, a
//!   refusal inside the map, or bytes outside it is an error.
//! - **Nothing is assumed about the regions.** Kind, bank, domain and byte
//!   order are `NotReported`; per-core profiles (Stage D) may fill them.
//! - **Pause and frame steps.** `PAUSE_TOGGLE` and `FRAMEADVANCE` act only on
//!   a key-press edge, and a command line and the frame it triggers are
//!   handled in one main-loop pass. So each is sent with a `GET_STATUS`, and
//!   a second `GET_STATUS` is awaited before anything else: it is read in a
//!   later pass, after the frame ran and the "key" was released.
//! - **Frame numbers.** The status reply has no frame number, so the
//!   adapter counts the single frames it steps. A count starts (new epoch)
//!   whenever the adapter pauses the game, and stops when the game resumes.
//! - **Witness.** A per-frame counter in game memory may confirm each step:
//!   one from a profile (the Spectrum's `FRAMES` at 0x5C78), or one found
//!   at setup by the engine's own unknown-value scan ("increased by 1" over
//!   single frame steps). Every step gets one of three verdicts:
//!   - **Verified**: the witness moved by exactly one.
//!   - **Unverified**: no usable witness: none, or it is frozen or moves
//!     irregularly (many games switch off or replace the ROM routine that
//!     updates `FRAMES`). The step is allowed; counts are
//!     [`FrameBasis::CountedUnverified`] and intervals are "stated, unverified".
//!   - **Contradicted**: a *trusted profile* witness (one that moved exactly
//!     once per step [`TRUST_AFTER`] times in a row) moved, but not by one.
//!     The step is refused and the count ends. A witness found by the search
//!     never contradicts: disagreement only makes it Unverified.
//!
//!   A search candidate must go up by exactly one on every single step and
//!   stay unchanged across two paused snapshots with no step between them.
//!   Ties go to the lowest address.
//!
//!   Limit: a step that silently did not run looks exactly like a frozen
//!   witness, so it is Unverified, not Contradicted. Only a witness that
//!   moves can contradict.

use std::time::Duration;

use archivefs_memscan::{
    BackendError, BackendReport, ByteOrder, Capabilities, CapabilityStatus, ContentIdentity,
    FrameBasis, FrameCount, MemoryBackend, REQUEST_CAP_STDIN, ReadReply, Region, RegionId, Value,
    ValueType,
};

use super::link::{Link, Noise};
use super::protocol::{ContentStatus, MAX_ADDRESS, MemoryReply, Request, Status};

/// A counter in game memory expected to move by one each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameWitness {
    pub address: u64,
    /// 1, 2 or 4 bytes.
    pub width: usize,
    pub order: ByteOrder,
}

impl FrameWitness {
    /// The ZX Spectrum's `FRAMES` system variable (Fuse 48K, measured in the spike).
    pub const SPECTRUM_FRAMES: Self = Self {
        address: 0x5C78,
        width: 2,
        order: ByteOrder::Little,
    };
}

/// Consecutive exact ticks before a witness is trusted (and can contradict).
pub const TRUST_AFTER: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WitnessSource {
    Profile,
    FoundByScan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WitnessState {
    None,
    /// Not (or no longer) trusted: it can verify a step but not contradict one.
    Candidate {
        witness: FrameWitness,
        source: WitnessSource,
        exact_ticks: u32,
    },
    Trusted {
        witness: FrameWitness,
        source: WitnessSource,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnverifiedReason {
    NoWitness,
    WitnessFrozen,
    WitnessIrregular { moved: u64 },
}

/// The verdict on one frame step. A contradicted step is an error instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepVerdict {
    Verified,
    Unverified(UnverifiedReason),
}

/// Optional witness search at setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WitnessSearch {
    /// Single frame steps to narrow over (at least 2).
    pub steps: u32,
    /// Skip the search when the memory map is larger than this.
    pub max_bytes: u64,
}

impl WitnessSearch {
    pub const DEFAULT: Self = Self {
        steps: 4,
        max_bytes: 1024 * 1024,
    };
}

/// Where to look for memory. Small regions between probe points can be
/// missed; a profile states the plan for each core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoveryPlan {
    /// Probe one byte every `step` from 0 up to `end`.
    pub end: u64,
    pub step: u64,
    /// Also probe one byte per MiB from max(end, 16 MiB) to 4 GiB.
    pub probe_high: bool,
}

impl DiscoveryPlan {
    /// A 64 KiB 8-bit machine (Spectrum 48K, Game Boy).
    pub const SIXTY_FOUR_K: Self = Self {
        end: 0x1_0000,
        step: 0x100,
        probe_high: false,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdinOptions {
    pub reply_timeout: Duration,
    /// For the first status, while content loads.
    pub startup_timeout: Duration,
    pub discovery: DiscoveryPlan,
    /// A witness from a profile, if the core has one.
    pub frame_witness: Option<FrameWitness>,
    /// Search for a witness when the profile has none or it does not tick.
    pub witness_search: Option<WitnessSearch>,
    pub request_cap: usize,
    /// The core as the caller knows it (RetroArch does not report it here).
    pub core_label: String,
}

impl StdinOptions {
    pub fn new(core_label: impl Into<String>, discovery: DiscoveryPlan) -> Self {
        Self {
            reply_timeout: Duration::from_secs(2),
            startup_timeout: Duration::from_secs(30),
            discovery,
            frame_witness: None,
            witness_search: Some(WitnessSearch::DEFAULT),
            request_cap: REQUEST_CAP_STDIN,
            core_label: core_label.into(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FrameState {
    epoch: u32,
    value: u64,
    live: bool,
    /// Every step in this epoch was Verified.
    verified: bool,
}

pub struct RetroArchStdinBackend {
    link: Link,
    options: StdinOptions,
    report: BackendReport,
    regions: Vec<Region>,
    /// Discovered descriptors: `(start, len)`, sorted, non-overlapping.
    segments: Vec<(u64, u64)>,
    capabilities: Capabilities,
    frames: FrameState,
    witness: WitnessState,
    last_step: Option<StepVerdict>,
}

fn identity_of(status: &ContentStatus) -> ContentIdentity {
    ContentIdentity {
        content_name: status.basename.clone(),
        content_crc32: Some(status.crc32),
    }
}

impl RetroArchStdinBackend {
    /// Waits for RetroArch to answer, discovers memory, and measures pause
    /// (and, with a [`FrameCheck`], frame stepping). Leaves the game paused.
    pub fn connect(mut link: Link, options: StdinOptions) -> Result<Self, BackendError> {
        if options.request_cap == 0 || options.discovery.step == 0 {
            return Err(BackendError::Refused(
                "request size and discovery step must be at least 1".into(),
            ));
        }
        link.send(&[Request::GetStatus])?;
        let first = match link.expect_status(options.startup_timeout)? {
            Status::Contentless => {
                return Err(BackendError::Refused(
                    "RetroArch is running without a game loaded".into(),
                ));
            }
            Status::Content(s) => s,
        };
        link.send(&[Request::Version, Request::GetStatus])?;
        let (_, versions) = link.expect_status_with_versions(options.reply_timeout)?;
        // Exactly one bare version line, or the version is not known.
        let frontend_version = match versions.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        };
        let report = BackendReport {
            frontend: "RetroArch".into(),
            frontend_version,
            core: options.core_label.clone(),
            system_label: Some(first.system.clone()),
            identity: identity_of(&first),
        };
        let mut backend = Self {
            link,
            options,
            report,
            regions: Vec::new(),
            segments: Vec::new(),
            capabilities: Capabilities::untested(),
            frames: FrameState {
                epoch: 0,
                value: 0,
                live: false,
                verified: false,
            },
            witness: WitnessState::None,
            last_step: None,
        };
        backend.discover()?;
        if backend.segments.is_empty() {
            return Err(BackendError::Refused(
                "no readable memory was found (the core may have no memory map)".into(),
            ));
        }
        let caps = &mut backend.capabilities;
        caps.scan = CapabilityStatus::Measured;
        caps.write = CapabilityStatus::Unsupported;
        caps.freeze = CapabilityStatus::Unsupported;
        caps.savestate = CapabilityStatus::Unsupported;
        caps.export = CapabilityStatus::Unsupported;
        caps.debugger = CapabilityStatus::Unsupported;
        // Observe both transitions before calling pause usable.
        if backend.status()?.paused {
            backend.resume()?;
        }
        backend.pause()?;
        backend.capabilities.pause = CapabilityStatus::Measured;
        backend.set_up_witness()?;
        if matches!(backend.witness, WitnessState::Trusted { .. }) {
            backend.capabilities.frame_advance = CapabilityStatus::Measured;
        }
        // Setup steps are not part of any count the caller uses.
        backend.start_count();
        Ok(backend)
    }

    /// Profile witness first; if it does not become trusted, search.
    fn set_up_witness(&mut self) -> Result<(), BackendError> {
        if let Some(witness) = self.options.frame_witness {
            self.witness = WitnessState::Candidate {
                witness,
                source: WitnessSource::Profile,
                exact_ticks: 0,
            };
            for _ in 0..TRUST_AFTER {
                self.frame_advance()?;
            }
            if matches!(self.witness, WitnessState::Trusted { .. }) {
                return Ok(());
            }
        }
        let Some(search) = self.options.witness_search else {
            return Ok(());
        };
        if let Some(found) = self.search_witness(search)? {
            let profile = self.witness;
            self.witness = WitnessState::Candidate {
                witness: found,
                source: WitnessSource::FoundByScan,
                exact_ticks: 0,
            };
            for _ in 0..TRUST_AFTER {
                self.frame_advance()?;
            }
            if !matches!(self.witness, WitnessState::Trusted { .. }) {
                self.witness = profile;
            }
        }
        Ok(())
    }

    /// The engine's unknown-value scan over single steps: bytes that went up
    /// by exactly one on every step and did not change while paused with no
    /// step. The lowest such address is returned.
    fn search_witness(
        &mut self,
        search: WitnessSearch,
    ) -> Result<Option<FrameWitness>, BackendError> {
        let total: u64 = self.segments.iter().map(|(_, l)| l).sum();
        if total > search.max_bytes || search.steps < 2 {
            return Ok(None);
        }
        // Steps during the search are judged against no witness.
        let saved = std::mem::replace(&mut self.witness, WitnessState::None);
        let result = self.search_witness_steps(search);
        self.witness = saved;
        result
    }

    fn search_witness_steps(
        &mut self,
        search: WitnessSearch,
    ) -> Result<Option<FrameWitness>, BackendError> {
        use archivefs_memscan::{
            Cancellation, CandidateLimits, InitialScan, Narrow, NoProgress, ScanSpec,
            SnapshotOptions, initial_scan, narrow, take_snapshot,
        };
        let identity = self.identity()?;
        let options = SnapshotOptions::default();
        let cancel = Cancellation::new();
        let limits = CandidateLimits::default();
        let snap = |b: &mut Self| {
            take_snapshot(b, &identity, None, &options, &NoProgress, &cancel)
                .map_err(|e| BackendError::Protocol(format!("witness search: {e}")))
        };
        let spec = ScanSpec::new(ValueType::U8);
        let mut previous = snap(self)?;
        let mut set = initial_scan(&previous, &spec, &InitialScan::Unknown, &limits, &cancel)
            .map_err(|e| BackendError::Protocol(format!("witness search: {e}")))?;
        for _ in 0..search.steps {
            self.frame_advance()?;
            let current = snap(self)?;
            set = narrow(
                &set,
                &previous,
                &current,
                &Narrow::IncreasedBy(Value::U8(1)),
                &limits,
                &cancel,
            )
            .map_err(|e| BackendError::Protocol(format!("witness search: {e}")))?;
            previous = current;
            if set.is_empty() {
                return Ok(None);
            }
        }
        // Paused, no step: a real frame counter cannot move.
        let still = snap(self)?;
        set = narrow(
            &set,
            &previous,
            &still,
            &Narrow::Unchanged,
            &limits,
            &cancel,
        )
        .map_err(|e| BackendError::Protocol(format!("witness search: {e}")))?;
        Ok(set.iter().next().map(|c| FrameWitness {
            address: c.address,
            width: 1,
            order: ByteOrder::Little,
        }))
    }

    pub fn witness(&self) -> WitnessState {
        self.witness
    }

    /// The verdict on the most recent frame step.
    pub fn last_step(&self) -> Option<StepVerdict> {
        self.last_step
    }

    pub fn noise(&self) -> Noise {
        self.link.noise()
    }

    pub fn report(&self) -> &BackendReport {
        &self.report
    }

    /// Discovered descriptors, `(start, len)`.
    pub fn segments(&self) -> &[(u64, u64)] {
        &self.segments
    }

    /// Asks RetroArch to quit (best effort). Stopping the process is the
    /// session's job.
    pub(super) fn send_quit(&mut self) {
        self.link.send_quit();
    }

    fn timeout(&self) -> Duration {
        self.options.reply_timeout
    }

    fn status(&mut self) -> Result<ContentStatus, BackendError> {
        self.link.send(&[Request::GetStatus])?;
        match self.link.expect_status(self.timeout())? {
            Status::Content(s) => Ok(s),
            Status::Contentless => Err(BackendError::NotRunning),
        }
    }

    /// Sends `request` with a status, then awaits a second status that is
    /// read in a later main-loop pass. Returns that second status.
    fn edge_command(&mut self, request: Request) -> Result<ContentStatus, BackendError> {
        self.link.send(&[request, Request::GetStatus])?;
        self.link.expect_status(self.timeout())?;
        self.status()
    }

    fn raw_read(&mut self, address: u64, len: u32) -> Result<MemoryReply, BackendError> {
        let address = u32::try_from(address)
            .map_err(|_| BackendError::Refused(format!("{address:#x} is beyond 32 bits")))?;
        self.link
            .send(&[Request::ReadCoreMemory { address, len }])?;
        self.link.expect_memory(self.timeout(), address)
    }

    fn mapped(&mut self, address: u64) -> Result<bool, BackendError> {
        Ok(matches!(
            self.raw_read(address, 1)?,
            MemoryReply::Bytes { bytes, .. } if !bytes.is_empty()
        ))
    }

    /// Finds the lowest mapped address of the run containing `hit`, not
    /// below `floor`.
    fn run_start(&mut self, floor: u64, hit: u64) -> Result<u64, BackendError> {
        // Binary search, assuming [start, hit] is contiguous ...
        let (mut lo, mut hi) = (floor, hit);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.mapped(mid)? {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        // ... then verify; fall back to a linear walk if it was not.
        if lo == floor || !self.mapped(lo - 1)? {
            return Ok(lo);
        }
        let mut a = hit;
        while a > floor && self.mapped(a - 1)? {
            a -= 1;
        }
        Ok(a)
    }

    fn discover(&mut self) -> Result<(), BackendError> {
        let plan = self.options.discovery;
        let mut hits = Vec::new();
        let end = plan.end.min(MAX_ADDRESS + 1);
        let mut a = 0u64;
        while a < end {
            if self.mapped(a)? {
                hits.push(a);
            }
            a += plan.step;
        }
        if plan.probe_high {
            let mut a = end.max(0x100_0000);
            while a <= MAX_ADDRESS {
                if self.mapped(a)? {
                    hits.push(a);
                }
                a += 0x10_0000;
            }
        }
        let cap = u32::try_from(self.options.request_cap).unwrap_or(u32::MAX);
        let mut covered = 0u64;
        let mut pieces: Vec<(u64, u64, bool)> = Vec::new(); // (start, len, ended short)
        for hit in hits {
            if hit < covered {
                continue;
            }
            let floor = covered.max(hit.saturating_sub(plan.step - 1));
            let mut addr = self.run_start(floor, hit)?;
            loop {
                if addr > MAX_ADDRESS {
                    break;
                }
                match self.raw_read(addr, cap)? {
                    MemoryReply::Bytes { bytes, .. } if !bytes.is_empty() => {
                        let n = bytes.len() as u64;
                        pieces.push((addr, n, n < u64::from(cap)));
                        addr += n;
                    }
                    _ => break,
                }
            }
            if addr <= hit {
                return Err(BackendError::Protocol(format!(
                    "{hit:#x} answered a probe but not a read from {addr:#x}"
                )));
            }
            covered = addr;
        }
        // A piece that filled the request continues into the next one.
        let mut segments: Vec<(u64, u64)> = Vec::new();
        let mut open = false;
        for (start, len, short) in pieces {
            match segments.last_mut() {
                Some((s, l)) if open && *s + *l == start => *l += len,
                _ => segments.push((start, len)),
            }
            open = !short;
        }
        let mut regions: Vec<Region> = Vec::new();
        for &(start, len) in &segments {
            match regions.last_mut() {
                Some(r) if r.start + r.len == start => {
                    r.len += len;
                    r.block_size = r.block_size.map(|b| b.max(len));
                }
                _ => {
                    let mut r = Region::unknown(RegionId(regions.len() as u32), start, len);
                    r.block_size = Some(len);
                    regions.push(r);
                }
            }
        }
        self.segments = segments;
        self.regions = regions;
        Ok(())
    }

    fn segment_end(&self, address: u64) -> Option<u64> {
        self.segments
            .iter()
            .find(|(s, l)| address >= *s && address < s + l)
            .map(|(s, l)| s + l)
    }

    fn read_witness(&mut self, check: FrameWitness) -> Result<u64, BackendError> {
        let ty = match check.width {
            1 => ValueType::U8,
            2 => ValueType::U16,
            4 => ValueType::U32,
            _ => {
                return Err(BackendError::Refused(
                    "witness width must be 1, 2 or 4".into(),
                ));
            }
        };
        let reply = self.read(check.address, check.width)?;
        Value::decode(ty, &reply.bytes, check.order)
            .and_then(|v| v.as_i128())
            .map(|v| v as u64)
            .ok_or_else(|| BackendError::Protocol("witness could not be decoded".into()))
    }

    fn start_count(&mut self) {
        self.frames = FrameState {
            epoch: self.frames.epoch + 1,
            value: 0,
            live: true,
            // Only a trusted witness can make a fresh count verified.
            verified: matches!(self.witness, WitnessState::Trusted { .. }),
        };
    }

    /// Judges one step from the witness's movement and updates its trust.
    fn judge_step(&mut self, moved: Option<u64>) -> Result<StepVerdict, BackendError> {
        let (witness, source, exact, trusted) = match self.witness {
            WitnessState::None => return Ok(StepVerdict::Unverified(UnverifiedReason::NoWitness)),
            WitnessState::Candidate {
                witness,
                source,
                exact_ticks,
            } => (witness, source, exact_ticks, false),
            WitnessState::Trusted { witness, source } => (witness, source, TRUST_AFTER, true),
        };
        let moved = moved.unwrap_or(0);
        let demote = |s: &mut Self| {
            s.witness = WitnessState::Candidate {
                witness,
                source,
                exact_ticks: 0,
            };
        };
        match moved {
            1 => {
                self.witness = if exact + 1 >= TRUST_AFTER {
                    WitnessState::Trusted { witness, source }
                } else {
                    WitnessState::Candidate {
                        witness,
                        source,
                        exact_ticks: exact + 1,
                    }
                };
                Ok(StepVerdict::Verified)
            }
            0 => {
                demote(self);
                Ok(StepVerdict::Unverified(UnverifiedReason::WitnessFrozen))
            }
            moved if trusted && source == WitnessSource::Profile => {
                demote(self);
                Err(BackendError::Protocol(format!(
                    "contradicted: one frame step moved the trusted witness at {:#x} by {moved}",
                    witness.address
                )))
            }
            moved => {
                demote(self);
                Ok(StepVerdict::Unverified(
                    UnverifiedReason::WitnessIrregular { moved },
                ))
            }
        }
    }
}

impl MemoryBackend for RetroArchStdinBackend {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        let status = self.status()?;
        let mut report = self.report.clone();
        report.identity = identity_of(&status);
        Ok(report)
    }

    fn regions(&self) -> &[Region] {
        &self.regions
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        self.status().map(|s| identity_of(&s))
    }

    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        if max_len == 0 {
            return Err(BackendError::Refused(
                "a read must ask for at least 1 byte".into(),
            ));
        }
        let len = u32::try_from(max_len).unwrap_or(u32::MAX);
        let segment_end = self.segment_end(addr);
        match self.raw_read(addr, len)? {
            MemoryReply::Refused { message, .. } => match segment_end {
                Some(_) => Err(BackendError::Protocol(format!(
                    "refused inside the discovered map at {addr:#x}: {message}"
                ))),
                None => Err(BackendError::Refused(message)),
            },
            MemoryReply::Bytes { bytes, .. } => {
                let Some(end) = segment_end else {
                    return Err(BackendError::Protocol(format!(
                        "{} bytes returned at {addr:#x}, outside the discovered map",
                        bytes.len()
                    )));
                };
                let expected = u64::from(len).min(end - addr);
                if bytes.len() as u64 != expected {
                    return Err(BackendError::Protocol(format!(
                        "expected exactly {expected} bytes at {addr:#x}, got {}",
                        bytes.len()
                    )));
                }
                Ok(ReadReply {
                    echoed_addr: addr,
                    bytes,
                })
            }
        }
    }

    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        let basis = if self.frames.verified {
            FrameBasis::CountedVerified
        } else {
            FrameBasis::CountedUnverified
        };
        Ok(self.frames.live.then_some(FrameCount {
            value: self.frames.value,
            basis,
            epoch: self.frames.epoch,
        }))
    }

    fn is_paused(&mut self) -> Result<bool, BackendError> {
        let paused = self.status()?.paused;
        if !paused {
            self.frames.live = false;
        }
        Ok(paused)
    }

    fn pause(&mut self) -> Result<(), BackendError> {
        if self.status()?.paused {
            if !self.frames.live {
                self.start_count();
            }
            return Ok(());
        }
        if !self.edge_command(Request::PauseToggle)?.paused {
            return Err(BackendError::Protocol(
                "PAUSE_TOGGLE did not pause the game".into(),
            ));
        }
        self.start_count();
        Ok(())
    }

    fn resume(&mut self) -> Result<(), BackendError> {
        self.frames.live = false;
        if !self.status()?.paused {
            return Ok(());
        }
        if self.edge_command(Request::PauseToggle)?.paused {
            return Err(BackendError::Protocol(
                "PAUSE_TOGGLE did not resume the game".into(),
            ));
        }
        Ok(())
    }

    fn frame_advance(&mut self) -> Result<(), BackendError> {
        if !self.status()?.paused {
            self.frames.live = false;
            return Err(BackendError::Refused(
                "pause the game before stepping a frame".into(),
            ));
        }
        if !self.frames.live {
            self.start_count();
        }
        let witness = match self.witness {
            WitnessState::None => None,
            WitnessState::Candidate { witness, .. } | WitnessState::Trusted { witness, .. } => {
                Some(witness)
            }
        };
        let before = witness.map(|w| self.read_witness(w)).transpose()?;
        if !self.edge_command(Request::FrameAdvance)?.paused {
            self.frames.live = false;
            return Err(BackendError::Protocol(
                "FRAMEADVANCE left the game running".into(),
            ));
        }
        let moved = match (witness, before) {
            (Some(w), Some(before)) => {
                let after = self.read_witness(w)?;
                let mask = if w.width >= 8 {
                    u64::MAX
                } else {
                    (1u64 << (8 * w.width)) - 1
                };
                Some(after.wrapping_sub(before) & mask)
            }
            _ => None,
        };
        let verdict = match self.judge_step(moved) {
            Ok(v) => v,
            Err(e) => {
                // Contradicted: the count can no longer be trusted at all.
                self.frames.live = false;
                return Err(e);
            }
        };
        if verdict != StepVerdict::Verified {
            self.frames.verified = false;
        }
        self.last_step = Some(verdict);
        self.frames.value += 1;
        Ok(())
    }
}
