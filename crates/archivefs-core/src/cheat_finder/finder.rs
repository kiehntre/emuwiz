//! One Cheat Finder run (Tier B: orchestration only).
//!
//! Picks nothing by itself: the caller names a [`Profile`]. This file
//! launches the session through the reviewed adapter, applies the profile
//! only when this session's memory matches it ([`apply_profile`]), runs the
//! read-only search commands of [`super::script`] through the memscan
//! engine, and words each result in plain English and JSON. It never writes
//! memory, and every result is stage 1: "address found, not tested".
//!
//! The session's scratch folder comes from [`ScratchFolder`]; it is
//! discarded only after RetroArch and its bus have stopped, and every
//! closing message says what really happened to it.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use archivefs_memscan::{
    Attr, BackendError, BackendReport, BankIdentity, ByteOrder, Cancellation, CandidateLimits,
    CandidateSet, Capabilities, ContentIdentity, FrameBasis, FrameCount, InitialScan,
    MemoryBackend, MemoryDomain, MemoryKind, Narrow, NoProgress, Provenance, ReadOptions,
    ReadReply, Region, RegionId, ResultStage, ScanSpec, Snapshot, SnapshotOptions, Value,
    ValueType, Writability, initial_scan, narrow, read_range, take_snapshot,
};
use serde_json::{Value as Json, json};

use super::profiles::{Area, Basis, Profile};
use super::retroarch_stdin::bus::DBUS_DAEMON;
use super::retroarch_stdin::{
    CoreOption, FinderEnvironment, FinderLaunch, FinderSession, FinderStartError, SessionStop,
    StdinOptions, StopOutcome, WitnessState,
};
use super::scratch_cleanup::{Discard, ScratchFolder};
use super::script::{Command, Compare, HELP, Start};

/// What the run is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Start, describe memory and frame counting, close.
    Probe,
    /// Search with commands.
    Find,
}

/// Everything needed to start a run.
#[derive(Debug, Clone)]
pub struct FinderArgs {
    pub profile: &'static Profile,
    pub mode: Mode,
    pub retroarch: PathBuf,
    pub core: PathBuf,
    /// The game file: only read, copied into scratch by the session.
    pub content: PathBuf,
    pub seed_config: Option<PathBuf>,
    pub firmware: Vec<PathBuf>,
    /// Where the session folder is created (see [`ScratchFolder::create`]).
    pub scratch_parent: PathBuf,
    pub environment: FinderEnvironment,
    /// Diagnostic: no profile frame counter and no counter search, so frame
    /// steps are never verified. Off by default.
    pub blind: bool,
    /// Diagnostic: on a start failure, keep the tail of RetroArch's output
    /// (see [`retroarch_output_tail`]). The CLI sets it only with `--debug`.
    pub diagnostics: bool,
}

/// Most lines kept from each RetroArch output source.
pub const OUTPUT_TAIL_LINES: usize = 40;
/// Most bytes read from the end of each log file.
const OUTPUT_TAIL_BYTES: u64 = 256 * 1024;

fn last_lines(bytes: &[u8], max_lines: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(max_lines)..].join("\n")
}

/// The last lines of RetroArch's standard error and of each log file in
/// the session's `scratch/logs` folder, read before scratch is discarded.
/// Only regular files directly in `logs/` are read, opened without
/// following links or blocking, and only their last 256 KiB.
pub fn retroarch_output_tail(scratch: &Path, stderr: &[u8], max_lines: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt;
    let mut out = String::new();
    let err = last_lines(stderr, max_lines);
    if !err.is_empty() {
        let _ = write!(out, "--- RetroArch standard error (last lines):\n{err}\n");
    }
    let mut logs: Vec<PathBuf> = std::fs::read_dir(scratch.join("logs"))
        .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    logs.sort();
    for path in logs {
        let Ok(mut file) = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)
        else {
            continue;
        };
        let Ok(meta) = file.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let start = meta.len().saturating_sub(OUTPUT_TAIL_BYTES);
        let mut bytes = Vec::new();
        if file.seek(SeekFrom::Start(start)).is_err()
            || file
                .take(OUTPUT_TAIL_BYTES)
                .read_to_end(&mut bytes)
                .is_err()
        {
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let _ = write!(
            out,
            "--- RetroArch log {name} (last lines):\n{}\n",
            last_lines(&bytes, max_lines)
        );
    }
    if out.is_empty() {
        out.push_str("RetroArch wrote no output the finder could read.");
    }
    out
}

/// One message for people, with its JSON form.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    pub json: Json,
}

/// Refuses before anything starts: unsupported profiles, and `find` on a
/// profile that only allows `probe`.
pub fn refusal(profile: &Profile, mode: Mode) -> Option<&'static str> {
    profile.start_refusal().or(match mode {
        Mode::Find => profile.search_refusal(),
        Mode::Probe => None,
    })
}

/// The adapter options for this profile. `blind` removes the profile's
/// frame counter and the counter search.
pub fn stdin_options(profile: &Profile, blind: bool) -> StdinOptions {
    let mut options = StdinOptions::new(profile.core_file, profile.discovery);
    options.input_polling = profile.input_polling;
    if blind {
        options.frame_witness = None;
        options.witness_search = None;
    } else {
        options.frame_witness = profile.witness;
    }
    options
}

/// The profile's core options, each through the adapter's allowlist.
pub fn core_options(profile: &Profile) -> Result<Vec<CoreOption>, String> {
    profile
        .core_options
        .iter()
        .map(|(name, value)| CoreOption::from_pair(name, value))
        .collect()
}

fn provenance(basis: Basis) -> Provenance {
    match basis {
        Basis::Spike | Basis::Adapter | Basis::Source => Provenance::VerifiedProfile,
        Basis::NotMeasured => Provenance::NotReported,
    }
}

/// Checks this session's memory against `profile` and returns the labelled
/// regions to search, or why the profile does not apply. Refuses when the
/// map is not exactly the required ranges plus whole optional ones, or a
/// byte check fails. Optional areas that are absent are left out.
pub fn apply_profile(
    profile: &Profile,
    backend: &mut dyn MemoryBackend,
) -> Result<Vec<Region>, String> {
    let found: Vec<Region> = backend.regions().to_vec();
    let runs: Vec<(u64, u64)> = found.iter().map(|r| (r.start, r.len)).collect();
    if !profile.map_matches(&runs) {
        return Err(format!(
            "this game's memory does not look like the {} profile expects (found {}), so the \
             finder will not label or search it",
            profile.title,
            ranges_text(&runs)
        ));
    }
    for check in profile.checks {
        let region = found
            .iter()
            .find(|r| r.contains_range(check.address, check.bytes.len() as u64))
            .ok_or_else(|| format!("{}: not in the memory map", check.what))?;
        let read = read_range(
            backend,
            region,
            check.address,
            check.bytes.len() as u64,
            &ReadOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .map_err(|e| format!("{}: could not be read ({e:?})", check.what))?;
        if read.bytes != check.bytes {
            return Err(format!(
                "{} does not match at {:#06x} (found {}), so this is not the machine the {} \
                 profile describes",
                check.what,
                check.address,
                hex_bytes(&read.bytes),
                profile.title
            ));
        }
    }
    let (order, order_basis) = profile.byte_order;
    let byte_order = match order_basis {
        Basis::NotMeasured => Attr::new(ByteOrder::Unknown, Provenance::NotReported),
        basis => Attr::new(order, provenance(basis)),
    };
    let mut regions = Vec::new();
    for area in profile.areas {
        let Some(host) = found
            .iter()
            .find(|r| r.contains_range(area.start, area.len))
        else {
            continue; // an optional area this game does not have
        };
        regions.push(region_for(
            RegionId(regions.len() as u32),
            area,
            byte_order,
            host,
        ));
    }
    Ok(regions)
}

fn region_for(id: RegionId, area: &Area, byte_order: Attr<ByteOrder>, host: &Region) -> Region {
    let p = provenance(area.labels);
    Region {
        id,
        start: area.start,
        len: area.len,
        domain: Attr::new(area.domain, p),
        bank: Attr::new(area.bank, p),
        kind: Attr::new(area.kind, p),
        byte_order,
        writable: Attr::new(Writability::Unknown, Provenance::NotReported),
        block_size: host.block_size,
    }
}

/// A backend whose regions are the profile's labelled areas. Everything
/// else goes to the session's own backend unchanged.
pub struct ProfiledBackend<'a> {
    inner: &'a mut dyn MemoryBackend,
    regions: &'a [Region],
}

impl<'a> ProfiledBackend<'a> {
    pub fn new(inner: &'a mut dyn MemoryBackend, regions: &'a [Region]) -> Self {
        Self { inner, regions }
    }
}

impl MemoryBackend for ProfiledBackend<'_> {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        self.inner.probe()
    }
    fn regions(&self) -> &[Region] {
        self.regions
    }
    fn capabilities(&self) -> &Capabilities {
        self.inner.capabilities()
    }
    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        self.inner.identity()
    }
    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        self.inner.read(addr, max_len)
    }
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        self.inner.frame_count()
    }
    fn is_paused(&mut self) -> Result<bool, BackendError> {
        self.inner.is_paused()
    }
    fn pause(&mut self) -> Result<(), BackendError> {
        self.inner.pause()
    }
    fn resume(&mut self) -> Result<(), BackendError> {
        self.inner.resume()
    }
    fn frame_advance(&mut self) -> Result<(), BackendError> {
        self.inner.frame_advance()
    }
}

/// Regions searched: RAM, and memory of unknown kind. ROM and I/O never.
pub fn searched(region: &Region) -> bool {
    matches!(region.kind.value, MemoryKind::Ram | MemoryKind::Unknown)
}

fn bank_known(region: &Region) -> bool {
    matches!(
        region.bank.value,
        BankIdentity::Fixed
            | BankIdentity::Banked {
                selector_known: true,
                bank: Some(_)
            }
    )
}

fn domain_name(d: MemoryDomain) -> &'static str {
    match d {
        MemoryDomain::CpuBus => "cpu_bus",
        MemoryDomain::SystemRam => "system_ram",
        MemoryDomain::WorkRam => "work_ram",
        MemoryDomain::HighRam => "high_ram",
        MemoryDomain::VideoRam => "video_ram",
        MemoryDomain::Oam => "oam",
        MemoryDomain::CartRam => "cart_ram",
        MemoryDomain::Io => "io",
        MemoryDomain::Unknown => "unknown",
    }
}

fn type_name(t: ValueType) -> &'static str {
    match t {
        ValueType::U8 => "u8",
        ValueType::I8 => "i8",
        ValueType::U16 => "u16",
        ValueType::I16 => "i16",
        ValueType::U32 => "u32",
        ValueType::I32 => "i32",
        ValueType::U64 => "u64",
        ValueType::I64 => "i64",
        ValueType::F32 => "f32",
        ValueType::F64 => "f64",
    }
}

fn value_json(v: Value) -> Json {
    match (v.as_i128(), v.as_f64()) {
        (Some(i), _) => i64::try_from(i)
            .map(Json::from)
            .unwrap_or_else(|_| Json::from(i.to_string())),
        (None, Some(f)) => json!(f),
        _ => Json::Null,
    }
}

fn value_text(v: Value) -> String {
    match (v.as_i128(), v.as_f64()) {
        (Some(i), _) => i.to_string(),
        (None, Some(f)) => f.to_string(),
        _ => "?".into(),
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn ranges_text(ranges: &[(u64, u64)]) -> String {
    if ranges.is_empty() {
        return "no memory".into();
    }
    ranges
        .iter()
        .map(|(s, l)| format!("{s:#06x}-{:#06x}", s + l - 1))
        .collect::<Vec<_>>()
        .join(", ")
}

fn plural(n: u64, one: &str, many: &str) -> String {
    let word = if n == 1 { one } else { many };
    format!("{n} {word}")
}

/// Frame counting as people should read it.
pub fn frames_reply(
    count: Option<FrameCount>,
    witness: Option<WitnessState>,
    blind: bool,
) -> Reply {
    let witness_addr = match witness {
        Some(WitnessState::Trusted { witness, .. }) => Some(format!("{:#06x}", witness.address)),
        _ => None,
    };
    let (state, text) = match count.map(|c| c.basis) {
        Some(FrameBasis::CountedVerified) => (
            "counted_verified",
            "Frame counting: checked (the machine's own frame counter moves with each step)."
                .to_string(),
        ),
        Some(FrameBasis::Reported) => (
            "reported",
            "Frame counting: reported by the emulator.".to_string(),
        ),
        Some(FrameBasis::CountedUnverified) | None => (
            "unverified",
            if blind {
                "Frame counting: not checked (blind run: no frame counter is used).".to_string()
            } else {
                "Frame counting: not checked (nothing confirmed that each step is one frame)."
                    .to_string()
            },
        ),
    };
    Reply {
        text,
        json: json!({"state": state, "witness": witness_addr, "blind": blind}),
    }
}

/// The search state of one run. Independent of the transport, so it is
/// tested against the engine's fake backend.
pub struct Search {
    profile: &'static Profile,
    identity: ContentIdentity,
    order: Option<ByteOrder>,
    set: Option<CandidateSet>,
    previous: Option<Snapshot>,
    last: Option<Snapshot>,
    blind: bool,
}

fn engine_error(e: impl std::fmt::Debug) -> String {
    format!("the search could not be done: {e:?}")
}

impl Search {
    pub fn new(profile: &'static Profile, identity: ContentIdentity, blind: bool) -> Self {
        Self {
            profile,
            identity,
            order: None,
            set: None,
            previous: None,
            last: None,
            blind,
        }
    }

    fn ensure_paused(b: &mut dyn MemoryBackend) -> Result<(), String> {
        if !b.is_paused().map_err(|e| e.to_string())? {
            b.pause().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn snapshot(&self, b: &mut dyn MemoryBackend) -> Result<Snapshot, String> {
        Self::ensure_paused(b)?;
        let selection: Vec<RegionId> = b
            .regions()
            .iter()
            .filter(|r| searched(r))
            .map(|r| r.id)
            .collect();
        take_snapshot(
            b,
            &self.identity,
            Some(&selection),
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .map_err(engine_error)
    }

    fn frames(b: &mut dyn MemoryBackend, blind: bool) -> Reply {
        frames_reply(b.frame_count().ok().flatten(), None, blind)
    }

    /// Runs one command. `Help` and `Quit` are answered here too; closing
    /// the session is the caller's job.
    pub fn run(&mut self, b: &mut dyn MemoryBackend, cmd: &Command) -> Result<Reply, String> {
        match *cmd {
            Command::Help => Ok(Reply {
                text: HELP.into(),
                json: json!({"event": "help"}),
            }),
            Command::Quit => Ok(Reply {
                text: "Closing the finder.".into(),
                json: json!({"event": "quit"}),
            }),
            Command::Order(order) => {
                self.order = Some(order);
                let word = if order == ByteOrder::Big {
                    "big"
                } else {
                    "little"
                };
                Ok(Reply {
                    text: format!(
                        "Byte order {word}-endian will be used from the next start (chosen by \
                         you, not measured)."
                    ),
                    json: json!({"event": "order", "order": word, "basis": "user_choice"}),
                })
            }
            Command::Play => {
                b.resume().map_err(|e| e.to_string())?;
                Ok(Reply {
                    text: "Playing. Type pause (or a search command) when ready.".into(),
                    json: json!({"event": "play"}),
                })
            }
            Command::Pause => {
                Self::ensure_paused(b)?;
                Ok(Reply {
                    text: "Paused.".into(),
                    json: json!({"event": "pause"}),
                })
            }
            Command::Step(n) => {
                Self::ensure_paused(b)?;
                for _ in 0..n {
                    b.frame_advance().map_err(|e| e.to_string())?;
                }
                let frames = Self::frames(b, self.blind);
                Ok(Reply {
                    text: format!(
                        "Stepped {}. Paused. {}",
                        plural(n.into(), "frame", "frames"),
                        frames.text
                    ),
                    json: json!({"event": "step", "frames_stepped": n, "frames": frames.json}),
                })
            }
            Command::Start { ty, start } => self.start(b, ty, start),
            Command::Compare(compare) => self.compare(b, compare),
            Command::List(limit) => self.list(b, limit),
        }
    }

    fn spec(&self, b: &dyn MemoryBackend, ty: ValueType) -> Result<ScanSpec, String> {
        let unknown_order = b
            .regions()
            .iter()
            .any(|r| searched(r) && r.byte_order.value == ByteOrder::Unknown);
        if ty.width() > 1 && self.order.is_none() && unknown_order {
            return Err(format!(
                "the {} profile does not know this machine's byte order. Say \"order little\" \
                 or \"order big\" first, then start again.",
                self.profile.title
            ));
        }
        Ok(ScanSpec {
            byte_order: self.order,
            ..ScanSpec::new(ty)
        })
    }

    fn start(
        &mut self,
        b: &mut dyn MemoryBackend,
        ty: ValueType,
        start: Start,
    ) -> Result<Reply, String> {
        let spec = self.spec(b, ty)?;
        let snapshot = self.snapshot(b)?;
        let mode = match start {
            Start::Unknown => InitialScan::Unknown,
            Start::Exact(v) => InitialScan::Exact(v),
        };
        let set = initial_scan(
            &snapshot,
            &spec,
            &mode,
            &CandidateLimits::default(),
            &Cancellation::new(),
        )
        .map_err(engine_error)?;
        let what = match start {
            Start::Unknown => format!("start {} unknown", type_name(ty)),
            Start::Exact(v) => format!("start {} exact {}", type_name(ty), value_text(v)),
        };
        self.set = Some(set);
        self.previous = None;
        self.last = Some(snapshot);
        Ok(self.scan_reply(b, &what))
    }

    fn compare(&mut self, b: &mut dyn MemoryBackend, compare: Compare) -> Result<Reply, String> {
        let (Some(set), Some(last)) = (self.set.as_ref(), self.last.as_ref()) else {
            return Err("start a search first (for example: start u8 unknown)".into());
        };
        let current = self.snapshot(b)?;
        let (mode, what) = match compare {
            Compare::Same => (Narrow::Unchanged, "same".to_string()),
            Compare::Changed => (Narrow::Changed, "changed".to_string()),
            Compare::Increased => (Narrow::Increased, "increased".to_string()),
            Compare::Decreased => (Narrow::Decreased, "decreased".to_string()),
            Compare::IncreasedBy(v) => (
                Narrow::IncreasedBy(v),
                format!("increased-by {}", value_text(v)),
            ),
            Compare::DecreasedBy(v) => (
                Narrow::DecreasedBy(v),
                format!("decreased-by {}", value_text(v)),
            ),
            Compare::Exact(v) => (Narrow::Exact(v), format!("exact {}", value_text(v))),
        };
        let next = narrow(
            set,
            last,
            &current,
            &mode,
            &CandidateLimits::default(),
            &Cancellation::new(),
        )
        .map_err(engine_error)?;
        self.set = Some(next);
        self.previous = self.last.replace(current);
        Ok(self.scan_reply(b, &what))
    }

    fn list(&mut self, b: &mut dyn MemoryBackend, limit: usize) -> Result<Reply, String> {
        if self.set.is_none() {
            return Err("start a search first (for example: start u8 unknown)".into());
        }
        let mut reply = self.scan_reply_limited(b, "list", limit);
        reply.json["event"] = json!("list");
        Ok(reply)
    }

    fn scan_reply(&self, b: &mut dyn MemoryBackend, command: &str) -> Reply {
        self.scan_reply_limited(b, command, 5)
    }

    fn value_in(
        snapshot: Option<&Snapshot>,
        region: &Region,
        addr: u64,
        spec: &ScanSpec,
    ) -> Option<Value> {
        let rs = snapshot?.region(region.id)?;
        let mut buf = vec![0u8; spec.value_type.width()];
        rs.read_at(addr, &mut buf).then_some(())?;
        let order = spec.byte_order.unwrap_or(region.byte_order.value);
        Value::decode(spec.value_type, &buf, order)
    }

    /// The result of a scan, shown as at most `limit` places.
    fn scan_reply_limited(&self, b: &mut dyn MemoryBackend, command: &str, limit: usize) -> Reply {
        let set = self.set.as_ref().expect("a search is running");
        let spec = *set.spec();
        let regions = b.regions().to_vec();
        let survivors = set.len();
        let mut shown = Vec::new();
        let mut lines = String::new();
        let mut all_banks_known = true;
        for c in set.iter().take(limit) {
            let Some(region) = regions.iter().find(|r| r.id == c.region) else {
                continue;
            };
            let area = self
                .profile
                .area_at(c.address)
                .map(|a| a.name)
                .unwrap_or("memory");
            let known = bank_known(region);
            all_banks_known &= known;
            let now = Self::value_in(self.last.as_ref(), region, c.address, &spec);
            let before = Self::value_in(self.previous.as_ref(), region, c.address, &spec);
            let _ = writeln!(
                lines,
                "  {:#06x} ({}, {}){}: now {}{}",
                c.address,
                plural(spec.value_type.width() as u64, "byte", "bytes"),
                area,
                if known { "" } else { ", bank unknown" },
                now.map(value_text).unwrap_or_else(|| "?".into()),
                before
                    .map(|v| format!(", was {}", value_text(v)))
                    .unwrap_or_default(),
            );
            shown.push(json!({
                "address": format!("{:#06x}", c.address),
                "region": area,
                "domain": domain_name(region.domain.value),
                "bank_known": known,
                "type": type_name(spec.value_type),
                "value": now.map(value_json).unwrap_or(Json::Null),
                "previous": before.map(value_json).unwrap_or(Json::Null),
            }));
        }
        let frames = frames_reply(b.frame_count().ok().flatten(), None, self.blind);
        let mut text = match survivors {
            0 => "No place matched every step. Type start to begin again.".to_string(),
            1 => {
                let line = lines.trim_start().trim_end().to_string();
                let mut t = format!(
                    "1 place left: {line}\nIt's the only place that matched what you did. It is \
                     an address only: it has not been tested by changing it, so it is not a \
                     cheat. It belongs to this core ({}) and may differ elsewhere.",
                    self.profile.title
                );
                if !all_banks_known {
                    t.push_str(
                        " Its memory bank is not known, so the same address may hold something \
                         else later.",
                    );
                }
                t
            }
            n => {
                let mut t = format!("{} still match.", plural(n, "place", "places"));
                if !lines.is_empty() {
                    let _ = write!(t, " First {}:\n{}", shown.len(), lines.trim_end());
                }
                t
            }
        };
        if survivors > 0 && frames.json["state"] != "counted_verified" {
            let _ = write!(text, "\n{}", frames.text);
        }
        Reply {
            text,
            json: json!({
                "event": "scan",
                "command": command,
                "survivors": survivors,
                "candidates": shown,
                "stage": "address_discovered",
                "stage_label": ResultStage::AddressDiscovered.label(),
                "bank_known": survivors > 0 && all_banks_known,
                "frames": frames.json,
                "profile": self.profile.id,
            }),
        }
    }
}

/// What the finder says about its memory when a run starts.
pub fn describe(
    profile: &Profile,
    regions: &[Region],
    report: &BackendReport,
    frames: Reply,
) -> Reply {
    let mut searched_bytes = 0;
    let mut searched_ranges = Vec::new();
    let mut skipped = Vec::new();
    for r in regions {
        let name = profile.area_at(r.start).map(|a| a.name).unwrap_or("memory");
        let range = format!("{:#06x}-{:#06x}", r.start, r.start + r.len - 1);
        if searched(r) {
            searched_bytes += r.len;
            searched_ranges
                .push(json!({"range": range, "name": name, "bank_known": bank_known(r)}));
        } else {
            skipped.push(format!("{name} {range}"));
        }
    }
    let content = &report.identity.content_name;
    let mut text = format!(
        "Starting the finder for {content} ({}).\nIt runs in its own window. Your real saves and \
         settings are not touched.\nSearching {} of memory",
        profile.title,
        size_text(searched_bytes)
    );
    if !skipped.is_empty() {
        let _ = write!(text, "; not searched: {}", skipped.join(", "));
    }
    text.push('.');
    for note in profile.notes {
        let _ = write!(text, "\nNote: {note}");
    }
    let _ = write!(text, "\n{}", frames.text);
    Reply {
        text,
        json: json!({
            "event": "started",
            "profile": profile.id,
            "backend": {
                "frontend": report.frontend,
                "version": report.frontend_version,
                "core": profile.core_file,
                "system_reported": report.system_label,
            },
            "content": {
                "name": content,
                "crc32": report.identity.content_crc32.map(|c| format!("{c:08x}")),
            },
            "searched": searched_ranges,
            "searched_bytes": searched_bytes,
            "not_searched": skipped,
            "frames": frames.json,
        }),
    }
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 && bytes.is_multiple_of(1024) {
        format!("{} KiB", bytes / 1024)
    } else {
        plural(bytes, "byte", "bytes")
    }
}

/// True when nothing of the session is still running, so its scratch
/// folder may be discarded.
pub fn stopped(outcome: &StopOutcome) -> bool {
    matches!(
        outcome,
        StopOutcome::AlreadyExited(_) | StopOutcome::ClosedOnQuit(_) | StopOutcome::ForceClosed(_)
    )
}

/// The closing sentence: the adapter's notice when the scratch folder was
/// really removed, otherwise the same news with where the folder was kept.
pub fn closing_notice(retroarch: &StopOutcome, discard: &Discard) -> String {
    match discard {
        Discard::Removed { .. } => retroarch.notice().to_string(),
        Discard::Kept { folder, reason } | Discard::PartlyRemoved { folder, reason, .. } => {
            let what = if matches!(discard, Discard::Kept { .. }) {
                "was kept in"
            } else {
                "was only partly removed from"
            };
            let head = match retroarch {
                StopOutcome::AlreadyExited(s) | StopOutcome::ClosedOnQuit(s) if s.success() => {
                    "Finder session closed."
                }
                StopOutcome::AlreadyExited(_) | StopOutcome::ClosedOnQuit(_) => {
                    "The finder stopped unexpectedly."
                }
                StopOutcome::ForceClosed(_) => "The finder had to be force-closed.",
                StopOutcome::StillRunning { .. } | StopOutcome::Failed(_) => {
                    "The finder is still running. Please close its window yourself."
                }
            };
            format!(
                "{head} Scratch data {what} {} ({reason}). Your real saves were not touched.",
                folder.display()
            )
        }
    }
}

fn finish(stop: &SessionStop, scratch: ScratchFolder) -> Reply {
    let discard = if stopped(&stop.retroarch) && stopped(&stop.bus) {
        scratch.discard()
    } else {
        let folder = scratch.folder().to_path_buf();
        log::warn!("cheat finder: scratch folder kept, the session may still be running");
        drop(scratch);
        Discard::Kept {
            folder,
            reason: "the session may still be running".into(),
        }
    };
    let text = closing_notice(&stop.retroarch, &discard);
    let removed = matches!(discard, Discard::Removed { .. });
    Reply {
        json: json!({"event": "closed", "notice": text, "scratch_removed": removed}),
        text,
    }
}

/// A started run: session, scratch folder, labelled regions and search.
pub struct FinderRun {
    session: FinderSession,
    scratch: ScratchFolder,
    regions: Vec<Region>,
    search: Search,
    pub started: Reply,
}

/// Why a run did not start, with what happened to its scratch folder.
#[derive(Debug, Clone, PartialEq)]
pub struct StartFailure {
    pub reason: String,
    pub closing: Option<Reply>,
    /// RetroArch's last output, only when [`FinderArgs::diagnostics`] is on.
    pub diagnostics: Option<String>,
}

impl FinderRun {
    pub fn start(args: FinderArgs) -> Result<Self, StartFailure> {
        let fail = |reason: String| StartFailure {
            reason,
            closing: None,
            diagnostics: None,
        };
        if let Some(r) = refusal(args.profile, args.mode) {
            return Err(fail(r.to_string()));
        }
        let core_options = core_options(args.profile).map_err(fail)?;
        let scratch = ScratchFolder::create(&args.scratch_parent)
            .map_err(|e| fail(format!("scratch folder: {e}")))?;
        let launch = FinderLaunch {
            program: args.retroarch.clone(),
            program_args: Vec::new(),
            core: args.core.clone(),
            content: args.content.clone(),
            seed_config: args.seed_config.clone(),
            firmware: args.firmware.clone(),
            scratch: scratch.scratch(),
            environment: args.environment.clone(),
            options: stdin_options(args.profile, args.blind),
            quit_wait: FinderLaunch::DEFAULT_QUIT_WAIT,
            term_wait: FinderLaunch::DEFAULT_TERM_WAIT,
            dbus_daemon: PathBuf::from(DBUS_DAEMON),
            core_options,
        };
        let mut session = match FinderSession::start(launch) {
            Ok(s) => s,
            Err(e) => {
                // Read before the scratch folder (and its logs) is discarded.
                let diagnostics = args.diagnostics.then(|| {
                    let stderr = match &e {
                        FinderStartError::Connect { stderr, .. } => stderr.as_slice(),
                        _ => &[],
                    };
                    retroarch_output_tail(&scratch.scratch(), stderr, OUTPUT_TAIL_LINES)
                });
                // Discard only when nothing of the session can still be running.
                let discard = match &e {
                    FinderStartError::Connect { stop, .. } if !stopped(stop) => None,
                    FinderStartError::Bus(_) => None,
                    _ => Some(scratch.discard()),
                };
                let closing = discard.map(|d| {
                    let text = match d {
                        Discard::Removed { .. } => {
                            "Scratch data was discarded. Your real saves were not touched.".to_string()
                        }
                        Discard::Kept { folder, reason } => format!(
                            "Scratch data was kept in {} ({reason}). Your real saves were not touched.",
                            folder.display()
                        ),
                        Discard::PartlyRemoved { folder, reason, .. } => format!(
                            "Scratch data was only partly removed from {} ({reason}). Your real \
                             saves were not touched.",
                            folder.display()
                        ),
                    };
                    Reply {
                        json: json!({"event": "closed", "notice": text}),
                        text,
                    }
                });
                return Err(StartFailure {
                    reason: e.to_string(),
                    closing,
                    diagnostics,
                });
            }
        };
        let blind = args.blind;
        let applied = apply_profile(args.profile, session.backend());
        let regions = match applied {
            Ok(r) => r,
            Err(reason) => {
                let stop = session.stop();
                let diagnostics = args.diagnostics.then(|| {
                    retroarch_output_tail(&scratch.scratch(), &stop.stderr, OUTPUT_TAIL_LINES)
                });
                return Err(StartFailure {
                    reason,
                    closing: Some(finish(&stop, scratch)),
                    diagnostics,
                });
            }
        };
        let backend = session.backend();
        let report = backend.report().clone();
        let witness = backend.witness();
        let count = MemoryBackend::frame_count(backend).ok().flatten();
        let frames = frames_reply(count, Some(witness), blind);
        let started = describe(args.profile, &regions, &report, frames);
        let search = Search::new(args.profile, report.identity.clone(), blind);
        Ok(Self {
            session,
            scratch,
            regions,
            search,
            started,
        })
    }

    pub fn run(&mut self, cmd: &Command) -> Result<Reply, String> {
        let mut b = ProfiledBackend::new(self.session.backend(), &self.regions);
        self.search.run(&mut b, cmd)
    }

    /// Stops RetroArch and its bus, then discards scratch if both stopped.
    pub fn close(self) -> Reply {
        let stop = self.session.stop();
        finish(&stop, self.scratch)
    }
}

/// How long `probe` lets the game run before describing frame counting.
pub const PROBE_SETTLE: Duration = Duration::from_millis(500);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cheat_finder::profiles::by_id;
    use crate::cheat_finder::script::parse_script;
    use archivefs_memscan::testing::{FakeBackend, FrameCounter};
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    fn spectrum_fake() -> FakeBackend {
        let mut ram = vec![0u8; 0x1_0000];
        ram[..4].copy_from_slice(&[0xF3, 0xAF, 0x11, 0xFF]);
        FakeBackend::new(ContentIdentity {
            content_name: "frogger".into(),
            content_crc32: Some(1),
        })
        .with_region(Region::unknown(RegionId(0), 0, 0x1_0000), ram)
        .with_counter(FrameCounter {
            address: 0x5C78,
            width: 2,
            order: ByteOrder::Little,
        })
        .with_frame_basis(FrameBasis::CountedVerified)
    }

    fn run_script(profile: &'static Profile, fake: &mut FakeBackend, script: &str) -> Vec<Reply> {
        let regions = apply_profile(profile, fake).unwrap();
        let identity = fake.identity().unwrap();
        let mut b = ProfiledBackend::new(fake, &regions);
        let mut search = Search::new(profile, identity, false);
        parse_script(script)
            .unwrap()
            .iter()
            .map(|(_, c)| search.run(&mut b, c).unwrap())
            .collect()
    }

    #[test]
    fn the_spectrum_profile_labels_the_map() {
        let p = by_id("spectrum-48k-fuse").unwrap();
        let regions = apply_profile(p, &mut spectrum_fake()).unwrap();
        assert_eq!(regions.len(), 3);
        assert_eq!(regions[0].kind.value, MemoryKind::Rom);
        assert!(!searched(&regions[0]), "ROM is not searched");
        assert_eq!(regions[2].domain.value, MemoryDomain::SystemRam);
        assert_eq!(regions[2].domain.provenance, Provenance::VerifiedProfile);
        assert_eq!(regions[2].byte_order.value, ByteOrder::Little);
    }

    #[test]
    fn a_profile_that_does_not_match_is_refused() {
        let p = by_id("spectrum-48k-fuse").unwrap();
        let mut fake = spectrum_fake();
        fake.set_bytes(0, &[0, 0, 0, 0]);
        let e = apply_profile(p, &mut fake).unwrap_err();
        assert!(e.contains("does not match"), "{e}");
        let mut short = FakeBackend::new(ContentIdentity {
            content_name: "x".into(),
            content_crc32: None,
        })
        .with_region(Region::unknown(RegionId(0), 0, 0x8000), vec![0; 0x8000]);
        let e = apply_profile(p, &mut short).unwrap_err();
        assert!(e.contains("does not look like"), "{e}");
    }

    #[test]
    fn optional_cart_ram_is_labelled_only_when_present() {
        let g = by_id("game-boy-gambatte").unwrap();
        let mut rom = vec![0u8; 0xE000];
        rom[0x104..0x108].copy_from_slice(&[0xCE, 0xED, 0x66, 0x66]);
        let id = ContentIdentity {
            content_name: "power pro".into(),
            content_crc32: None,
        };
        let mut with_ram = FakeBackend::new(id.clone())
            .with_region(Region::unknown(RegionId(0), 0, 0xE000), rom.clone());
        let regions = apply_profile(g, &mut with_ram).unwrap();
        let ram = regions.iter().find(|r| r.start == 0xA000).unwrap();
        assert_eq!(ram.domain.value, MemoryDomain::CartRam);
        assert!(!bank_known(ram));
        let mut without = FakeBackend::new(id)
            .with_region(
                Region::unknown(RegionId(0), 0, 0xA000),
                rom[..0xA000].to_vec(),
            )
            .with_region(
                Region::unknown(RegionId(1), 0xC000, 0x2000),
                vec![0; 0x2000],
            );
        let regions = apply_profile(g, &mut without).unwrap();
        assert!(regions.iter().all(|r| r.start != 0xA000));
    }

    #[test]
    fn the_gate_4a_script_finds_only_frames_and_says_so_plainly() {
        let p = by_id("spectrum-48k-fuse").unwrap();
        let script = "start u16 unknown\n\
                      step 1\nincreased-by 1\nstep 1\nincreased-by 1\n\
                      step 1\nincreased-by 1\nstep 1\nincreased-by 1\n\
                      same\nstep 3\nincreased-by 3\nlist\n";
        let replies = run_script(p, &mut spectrum_fake(), script);
        let last_scan = &replies[replies.len() - 2];
        assert_eq!(last_scan.json["survivors"], 1);
        assert_eq!(last_scan.json["candidates"][0]["address"], "0x5c78");
        assert_eq!(last_scan.json["bank_known"], true);
        assert_eq!(last_scan.json["stage"], "address_discovered");
        assert!(last_scan.json.get("exportable").is_none());
        let t = &last_scan.text;
        assert!(
            t.contains("It's the only place that matched what you did."),
            "{t}"
        );
        assert!(t.contains("not a cheat"), "{t}");
        for word in ["lives", "counter", "health", "score"] {
            assert!(!t.to_lowercase().contains(word), "names the value: {t}");
        }
    }

    #[test]
    fn a_multi_byte_search_with_unknown_byte_order_asks_for_one() {
        let g = by_id("game-boy-gambatte").unwrap();
        let mut rom = vec![0u8; 0xA000];
        rom[0x104..0x108].copy_from_slice(&[0xCE, 0xED, 0x66, 0x66]);
        let mut fake = FakeBackend::new(ContentIdentity {
            content_name: "sml".into(),
            content_crc32: None,
        })
        .with_region(Region::unknown(RegionId(0), 0, 0xA000), rom)
        .with_region(
            Region::unknown(RegionId(1), 0xC000, 0x2000),
            vec![0; 0x2000],
        );
        let regions = apply_profile(g, &mut fake).unwrap();
        let identity = fake.identity().unwrap();
        let mut b = ProfiledBackend::new(&mut fake, &regions);
        let mut s = Search::new(g, identity, false);
        let start = Command::Start {
            ty: ValueType::U16,
            start: Start::Unknown,
        };
        let e = s.run(&mut b, &start).unwrap_err();
        assert!(e.contains("order little"), "{e}");
        s.run(&mut b, &Command::Order(ByteOrder::Little)).unwrap();
        assert!(s.run(&mut b, &start).is_ok());
        assert!(
            s.run(
                &mut b,
                &Command::Start {
                    ty: ValueType::U8,
                    start: Start::Unknown
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn blind_options_use_no_frame_counter() {
        let p = by_id("spectrum-48k-fuse").unwrap();
        let normal = stdin_options(p, false);
        assert!(normal.frame_witness.is_some() && normal.witness_search.is_some());
        let blind = stdin_options(p, true);
        assert!(blind.frame_witness.is_none() && blind.witness_search.is_none());
        let r = frames_reply(None, None, true);
        assert!(r.text.contains("not checked (blind run"), "{}", r.text);
        assert_eq!(r.json["blind"], true);
    }

    #[test]
    fn refusals_come_before_anything_starts() {
        let amiga = by_id("amiga-puae").unwrap();
        assert!(refusal(amiga, Mode::Probe).is_none());
        assert!(refusal(amiga, Mode::Find).unwrap().contains("Amiga"));
        let st = by_id("atari-st-hatari").unwrap();
        assert!(refusal(st, Mode::Probe).is_some());
        assert!(refusal(by_id("spectrum-48k-fuse").unwrap(), Mode::Find).is_none());
    }

    #[test]
    fn every_profile_core_option_passes_the_allowlist() {
        for p in crate::cheat_finder::profiles::PROFILES {
            assert!(core_options(p).is_ok(), "{}", p.id);
        }
    }

    #[test]
    fn output_tail_reads_only_the_last_lines_of_real_log_files() {
        let root = tempfile::tempdir().unwrap();
        let logs = root.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        let text: String = (1..=100).map(|i| format!("line {i}\n")).collect();
        std::fs::write(logs.join("retroarch.log"), text).unwrap();
        let outside = root.path().join("outside.log");
        std::fs::write(&outside, "SECRET outside the logs folder\n").unwrap();
        std::os::unix::fs::symlink(&outside, logs.join("linked.log")).unwrap();
        let t = retroarch_output_tail(root.path(), b"\nfirst\n\nlast error\n", 3);
        assert!(
            t.contains("standard error") && t.contains("first\nlast error"),
            "{t}"
        );
        assert!(t.contains("line 98\nline 99\nline 100"), "{t}");
        assert!(!t.contains("line 97"), "{t}");
        assert!(!t.contains("SECRET"), "a link is never followed: {t}");
        let empty = tempfile::tempdir().unwrap();
        assert!(retroarch_output_tail(empty.path(), b"", 3).contains("no output"));
    }

    #[test]
    fn closing_says_what_happened_to_scratch() {
        let ok = StopOutcome::ClosedOnQuit(ExitStatus::from_raw(0));
        let removed = Discard::Removed {
            files: 1,
            dirs: 1,
            links: 0,
            bytes: 1,
        };
        assert!(closing_notice(&ok, &removed).contains("Scratch data discarded"));
        let kept = Discard::Kept {
            folder: "/s/session-1".into(),
            reason: "the marker does not hold this session's token".into(),
        };
        let t = closing_notice(&ok, &kept);
        assert!(
            t.contains("kept in /s/session-1") && !t.contains("discarded"),
            "{t}"
        );
        let crashed = StopOutcome::ClosedOnQuit(ExitStatus::from_raw(134));
        assert!(closing_notice(&crashed, &kept).starts_with("The finder stopped unexpectedly."));
        let partly = Discard::PartlyRemoved {
            folder: "/s/session-1".into(),
            reason: "removal stopped part way: denied".into(),
            remaining: None,
        };
        let t = closing_notice(&ok, &partly);
        assert!(t.contains("only partly removed from /s/session-1"), "{t}");
        assert!(!stopped(&StopOutcome::StillRunning { pid: 1 }));
        assert!(stopped(&StopOutcome::ForceClosed(ExitStatus::from_raw(15))));
    }
}
