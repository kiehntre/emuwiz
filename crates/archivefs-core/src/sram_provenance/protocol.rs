use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    os::unix::ffi::OsStringExt,
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32},
    },
    time::Duration,
};
#[derive(Clone, Debug)]
struct Pending {
    path: PathBuf,
    stamp: Stamp,
    bytes: Option<Vec<u8>>,
}
#[derive(Default)]
struct ReadEvidence {
    full: Option<Vec<u8>>,
    probes: Vec<(usize, Vec<u8>)>,
}
/// A save with no origin record for this game was opened for reading.
/// Capture decides whether that is a save made before tracking or one
/// recorded for something else (see `capture`).
pub(super) const UNRECORDED_OPEN: &str =
    "A save with no tracking record for this game was opened for reading";
#[derive(Default)]
pub(super) struct Transcript {
    initialized: bool,
    mapped: bool,
    configured: bool,
    loads: usize,
    loaded: bool,
    active: bool,
    ended: bool,
    pub reason: Option<String>,
    open: BTreeMap<(u32, u64), Pending>,
    read_paths: BTreeSet<PathBuf>,
    /// Saves opened for reading that no origin of this game names. Noted,
    /// never evidence; observation continues so a later problem still shows.
    unrecorded: BTreeSet<PathBuf>,
    read_verified: BTreeSet<PathBuf>,
    reads: BTreeMap<PathBuf, ReadEvidence>,
    read_bytes: usize,
    pub artifacts: BTreeMap<PathBuf, Object>,
}
impl Transcript {
    /// Saves read that no origin of this game names.
    pub(super) fn unrecorded(&self) -> &BTreeSet<PathBuf> {
        &self.unrecorded
    }
    /// Everything about the session was observed and proved, except that it
    /// read saves no origin of this game names (Codex on #728: only then can
    /// the session be "made before tracking"; any other problem is a failure).
    pub(super) fn complete_but_unrecorded(&self) -> bool {
        self.lifecycle_complete()
            && self
                .read_paths
                .iter()
                .all(|p| self.read_verified.contains(p) || self.unrecorded.contains(p))
            && self.reason.is_none()
    }
    fn lifecycle_complete(&self) -> bool {
        self.initialized
            && self.mapped
            && self.configured
            && self.loads == 1
            && self.loaded
            && self.ended
            && !self.active
            && self.open.is_empty()
    }
    fn refuse(&mut self, why: impl Into<String>) {
        if self.reason.is_none() {
            self.reason = Some(why.into());
        }
    }
    pub fn complete(&self) -> bool {
        self.lifecycle_complete()
            && self.unrecorded.is_empty()
            && self.read_paths.is_subset(&self.read_verified)
            && self.reason.is_none()
    }
    fn file(
        &mut self,
        kind: u32,
        payload: &[u8],
        ctx: &Context,
        eligible: &BTreeMap<PathBuf, SramOrigin>,
    ) -> Result<(), String> {
        let mut r = Wire(payload);
        let fd = r.u32()?;
        let flags = r.u32()?;
        let token = r.u64()?;
        let stamp = r.stamp()?;
        let n = r.u32()? as usize;
        if fd < 3 || n > 4095 {
            return Err("Invalid observer descriptor/path".into());
        }
        let path = PathBuf::from(std::ffi::OsString::from_vec(r.bytes(n)?.to_vec()));
        let n = r.u32()? as usize;
        if n > MAX_RAM {
            return Err("Observer SRAM limit exceeded".into());
        }
        let bytes = r.bytes(n)?.to_vec();
        if !r.0.is_empty() {
            return Err("Trailing observer data".into());
        }
        if !path.starts_with(&ctx.scope.saves) || !path.is_absolute() {
            return Err("SRAM accessed outside the selected save scope".into());
        }
        let key = (fd, token);
        match kind {
            4 => {
                if self.open.keys().any(|(other, _)| *other == fd) {
                    return Err("Ambiguous descriptor reuse".into());
                }
                if flags & 1 != 0 {
                    self.read_paths.insert(path.clone());
                    match eligible.get(&path) {
                        None => {
                            self.unrecorded.insert(path.clone());
                        }
                        Some(e) if e.artifact.stamp != stamp => {
                            return Err(
                                "A recorded SRAM artifact was opened for reading after it changed"
                                    .into(),
                            );
                        }
                        Some(_) => {}
                    }
                }
                self.open.insert(
                    key,
                    Pending {
                        path,
                        stamp,
                        bytes: None,
                    },
                );
            }
            5 => {
                let p = self
                    .open
                    .get(&key)
                    .ok_or("Read without an observed descriptor open")?;
                if p.path != path || !p.stamp.object(&stamp) {
                    return Err("Read descriptor identity changed".into());
                }
                if self.unrecorded.contains(&path) {
                    // Never evidence: the session cannot record provenance.
                    return Ok(());
                }
                let e = eligible
                    .get(&path)
                    .ok_or("Unattested historical SRAM read")?;
                if e.artifact.stamp != stamp {
                    return Err("Historical SRAM changed while being read".into());
                }
                let offset = flags
                    .checked_sub(1)
                    .ok_or("Historical SRAM read offset unavailable")?
                    as usize;
                let end = offset
                    .checked_add(bytes.len())
                    .filter(|end| *end <= stamp.size as usize && *end <= MAX_RAM)
                    .ok_or("Historical SRAM read range exceeds sealed evidence")?;
                if bytes.is_empty() {
                    return Ok(());
                }
                self.read_bytes = self
                    .read_bytes
                    .checked_add(bytes.len())
                    .filter(|n| *n <= 4 * MAX_RAM)
                    .ok_or("Historical SRAM read evidence limit exceeded")?;
                let input = self.reads.entry(path.clone()).or_default();
                if offset == 0 && bytes.len() as u64 == stamp.size {
                    if sha(&bytes) != e.artifact.sha256
                        || input.probes.iter().any(|(offset, probe)| {
                            bytes[*offset..*offset + probe.len()] != probe[..]
                        })
                    {
                        return Err("Historical SRAM read did not match its sealed evidence or prior probes".into());
                    }
                    input.full = Some(bytes);
                    input.probes.clear();
                    self.read_verified.insert(path);
                } else if let Some(full) = &input.full {
                    if full[offset..end] != bytes[..] {
                        return Err(
                            "Historical SRAM probe disagrees with verified full read".into()
                        );
                    }
                } else {
                    input.probes.push((offset, bytes));
                }
            }
            8 => {
                if !self.active || self.loads != 1 {
                    return Err("SRAM write without one verified loaded cartridge".into());
                }
                let p = self
                    .open
                    .get_mut(&key)
                    .ok_or("Write without an observed descriptor open")?;
                if p.path != path || !p.stamp.object(&stamp) {
                    return Err("Write descriptor identity changed".into());
                }
                self.artifacts.remove(&path);
                p.bytes = if flags == 2 && !bytes.is_empty() {
                    Some(bytes)
                } else {
                    None
                };
            }
            10 => {
                let p = self
                    .open
                    .remove(&key)
                    .ok_or("Close without an observed descriptor lifetime")?;
                if p.path != path || !p.stamp.object(&stamp) {
                    return Err("Close descriptor identity changed".into());
                }
                if let Some(bytes) = p.bytes {
                    if stamp.links != 1
                        || stamp.size != bytes.len() as u64
                        || stamp.mode & libc::S_IFMT != libc::S_IFREG
                    {
                        return Err("Ambiguous SRAM artifact at close".into());
                    }
                    // A save no record names, read and then written again
                    // (RetroArch writes the save back when it closes): what
                    // was written is kept as observed, for the person to
                    // confirm. It is never an origin: the session stays
                    // incomplete because of the unrecorded read.
                    if self.read_paths.contains(&path)
                        && !self.read_verified.contains(&path)
                        && !self.unrecorded.contains(&path)
                    {
                        return Err("Unattested or changed historical SRAM was opened/read".into());
                    }
                    self.artifacts.insert(
                        path.clone(),
                        Object {
                            path,
                            stamp,
                            sha256: sha(&bytes),
                        },
                    );
                }
            }
            _ => return Err("Unknown file event".into()),
        }
        Ok(())
    }
}
struct Wire<'a>(&'a [u8]);
impl<'a> Wire<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        if n > self.0.len() {
            return Err("Truncated observer event".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
    fn stamp(&mut self) -> Result<Stamp, String> {
        let mut v = [0; 10];
        for n in &mut v {
            *n = self.u64()?;
        }
        Ok(Stamp {
            device: v[0],
            inode: v[1],
            size: v[2],
            modified: v[3] as i64,
            modified_ns: v[4] as i64,
            changed: v[5] as i64,
            changed_ns: v[6] as i64,
            links: v[7],
            mode: v[8] as u32,
            uid: v[9] as u32,
        })
    }
}
pub(super) fn mapping_matches(maps: &str, address: u64, expected: &Stamp) -> bool {
    maps.lines().any(|line| {
        let p: Vec<_> = line.split_whitespace().collect();
        if p.len() < 5 || !p[1].contains('x') {
            return false;
        }
        let Some((a, b)) = p[0].split_once('-') else {
            return false;
        };
        let Some((major, minor)) = p[3].split_once(':') else {
            return false;
        };
        let (Ok(a), Ok(b), Ok(major), Ok(minor), Ok(ino)) = (
            u64::from_str_radix(a, 16),
            u64::from_str_radix(b, 16),
            u64::from_str_radix(major, 16),
            u64::from_str_radix(minor, 16),
            p[4].parse::<u64>(),
        ) else {
            return false;
        };
        address >= a
            && address < b
            && ino == expected.inode
            && major == libc::major(expected.device) as u64
            && minor == libc::minor(expected.device) as u64
    })
}
pub(super) fn read(
    mut stream: UnixStream,
    ctx: Context,
    // The settings file RetroArch was started with, as proved at launch: the
    // real settings, or Play with cheats' attested composed settings.
    config_stamp: &Stamp,
    eligible: BTreeMap<PathBuf, SramOrigin>,
    pid: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
) -> Transcript {
    let mut t = Transcript::default();
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
    let result = (|| -> Result<(), String> {
        let mut total = 0;
        loop {
            let mut head = [0; 16];
            read_exact(&mut stream, &mut head, &stop)?;
            let mut r = Wire(&head);
            let kind = r.u32()?;
            let n = r.u32()? as usize;
            let sender = r.u32()?;
            let reserved = r.u32()?;
            // The one game load may be as large as a file EmuWiz will hash
            // (S6: Game Boy Advance games reach 32 MiB); it is counted apart
            // from everything else the observer sends.
            let limit = if kind == 3 && t.loads == 0 {
                MAX_FILE as usize
            } else {
                total += n + 16;
                8 * 1024 * 1024
            };
            if n > limit || total > 32 * 1024 * 1024 || reserved != 0 {
                return Err("Observer bounds/protocol exceeded".into());
            }
            while pid.load(Ordering::Acquire) == 0 && !stop.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            if sender != pid.load(Ordering::Acquire) {
                return Err("Unexpected observer process".into());
            }
            let mut bytes = vec![0; n];
            read_exact(&mut stream, &mut bytes, &stop)?;
            match kind {
                1 if !t.initialized && n == 0 => t.initialized = true,
                2 if t.initialized && !t.mapped && n == 8 => {
                    let address = u64::from_le_bytes(bytes.as_slice().try_into().unwrap());
                    let actual =
                        fs::metadata(format!("/proc/{sender}/exe")).map_err(|e| e.to_string())?;
                    let maps = fs::read_to_string(format!("/proc/{sender}/maps"))
                        .map_err(|e| e.to_string())?;
                    t.mapped = Stamp::from_metadata(&actual).object(&ctx.executable.stamp)
                        && mapping_matches(&maps, address, &ctx.core.stamp);
                    stream
                        .write_all(&[u8::from(t.mapped)])
                        .map_err(|e| e.to_string())?;
                    if !t.mapped {
                        return Err("Loaded executable/core mapping differs from retained preflight objects".into());
                    }
                }
                11 if t.initialized && n == 80 => {
                    let opened = Wire(&bytes).stamp()?;
                    // RetroArch starts with exactly the settings proved at
                    // launch. It may then rewrite that same file itself (a
                    // first run fills it in as it starts) and read it again
                    // as it closes: still the selected file, and what it
                    // then says is judged against the launch settings when
                    // the session ends. Another file in its place is not.
                    let selected = if t.configured {
                        opened.object(config_stamp)
                    } else {
                        opened == *config_stamp
                    };
                    if !selected {
                        return Err(
                            "Opened native configuration differs from selected scope".into()
                        );
                    }
                    t.configured = true;
                }
                3 if t.mapped => {
                    t.loads += 1;
                    let valid = t.loads == 1 && sha(&bytes) == ctx.cartridge.sha256;
                    stream
                        .write_all(&[u8::from(valid)])
                        .map_err(|e| e.to_string())?;
                    if !valid {
                        return Err("Additional or different cartridge load".into());
                    }
                }
                6 if n == 4 && t.loads == 1 && !t.loaded => {
                    if bytes != 1u32.to_le_bytes() {
                        return Err("Cartridge load failed".into());
                    }
                    t.loaded = true;
                    t.active = true;
                }
                7 if n == 0 && t.active => {
                    t.active = false;
                }
                4 | 5 | 8 | 10 => t.file(kind, &bytes, &ctx, &eligible)?,
                9 if n == 4 => {
                    let flags = u32::from_le_bytes(bytes.as_slice().try_into().unwrap());
                    if flags != 0 {
                        let why = if flags & 2 != 0 {
                            "The native session spawned child processes; origin capture was refused"
                        } else if flags & 1 != 0 {
                            "A save state or subsystem was loaded; SRAM origin capture was refused"
                        } else {
                            "Unsupported or ambiguous native I/O/memory lifecycle; no SRAM provenance"
                        };
                        return Err(why.into());
                    }
                    // A save no record names is not a failed read: the
                    // session is "made before tracking" (see
                    // `complete_but_unrecorded`), and says so later.
                    if t.read_paths
                        .iter()
                        .any(|p| !t.read_verified.contains(p) && !t.unrecorded.contains(p))
                    {
                        return Err("Historical SRAM lacked a complete verified read; probes alone establish no origin".into());
                    }
                    t.ended = true;
                    break;
                }
                _ => return Err("Unexpected observer lifecycle event".into()),
            }
        }
        if !t.complete() && !t.complete_but_unrecorded() {
            return Err("Incomplete observed cartridge lifecycle".into());
        }
        Ok(())
    })();
    if let Err(e) = result {
        t.refuse(e);
    }
    t
}
fn read_exact(s: &mut UnixStream, mut b: &mut [u8], stop: &AtomicBool) -> Result<(), String> {
    while !b.is_empty() {
        if stop.load(Ordering::Acquire) {
            return Err("Interrupted observer stream".into());
        }
        match s.read(b) {
            Ok(0) => return Err("Incomplete observer stream".into()),
            Ok(n) => b = &mut b[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

/// Owner 2026-12-03: opening a save no record names is told apart from
/// opening a recorded save that changed, and only the first, for a path no
/// record claims for any game, is "made before tracking".
#[cfg(test)]
pub(super) fn check_unrecorded_reads(ctx: &Context, origin: &SramOrigin) {
    use super::capture::made_before_tracking;
    use std::os::unix::ffi::OsStrExt;
    // Descriptor 4, the read flag, token 1; the kind is passed to `file`.
    fn event(origin: &SramOrigin) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(4u32.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        out.extend(1u64.to_le_bytes());
        let s = &origin.artifact.stamp;
        for n in [
            s.device,
            s.inode,
            s.size,
            s.modified as u64,
            s.modified_ns as u64,
            s.changed as u64,
            s.changed_ns as u64,
            s.links,
            s.mode as u64,
            s.uid as u64,
        ] {
            out.extend(n.to_le_bytes());
        }
        let path = origin.artifact.path.as_os_str().as_bytes();
        out.extend((path.len() as u32).to_le_bytes());
        out.extend(path);
        out.extend(0u32.to_le_bytes());
        out
    }
    // A session whose whole lifecycle was observed.
    let observed = || Transcript {
        initialized: true,
        mapped: true,
        configured: true,
        loads: 1,
        loaded: true,
        ended: true,
        ..Transcript::default()
    };
    let mut other = origin.clone();
    other.artifact.path = origin.artifact.path.with_file_name("other-game.srm");
    let none = BTreeMap::new();
    let unclaimed = BTreeSet::new();
    let claimed = BTreeSet::from([other.artifact.path.clone()]);
    // Only an unrecorded read (opened, read, closed): made before tracking,
    // unless any record, for any game, names the path. Never complete.
    let mut t = observed();
    t.file(4, &event(&other), ctx, &none).unwrap();
    t.file(10, &event(&other), ctx, &none).unwrap();
    assert!(!t.complete());
    assert!(t.reason.is_none());
    assert!(made_before_tracking(&t, &unclaimed));
    assert!(!made_before_tracking(&t, &claimed));
    // Real RetroArch (C2 acceptance 2026-12-04): the save no record names is
    // read at the start and written back at the end. Still made before
    // tracking, never complete, and what was written is kept as observed.
    let mut t = observed();
    t.file(4, &event(&other), ctx, &none).unwrap();
    t.file(10, &event(&other), ctx, &none).unwrap();
    let written = b"what the game wrote";
    let mut after = other.clone();
    after.artifact.stamp.size = written.len() as u64;
    after.artifact.stamp.links = 1;
    after.artifact.stamp.mode = libc::S_IFREG | 0o600;
    let with = |flags: u32, bytes: &[u8]| {
        let mut out = event(&after);
        out[4..8].copy_from_slice(&flags.to_le_bytes());
        let end = out.len() - 4;
        out.truncate(end);
        out.extend((bytes.len() as u32).to_le_bytes());
        out.extend(bytes);
        out
    };
    t.active = true;
    t.file(4, &with(0, b""), ctx, &none).unwrap();
    t.file(8, &with(2, written), ctx, &none).unwrap();
    t.file(10, &with(0, b""), ctx, &none).unwrap();
    t.active = false;
    assert!(t.reason.is_none() && !t.complete());
    assert!(made_before_tracking(&t, &unclaimed));
    assert_eq!(
        t.artifacts.get(&other.artifact.path).map(|o| &o.sha256),
        Some(&sha(written))
    );
    // Codex on #728: a later problem in the same session is still seen. An
    // unrecorded read, then a recorded save opened after it changed: Failed.
    let mut stale = origin.clone();
    stale.artifact.stamp.size += 1;
    let recorded = BTreeMap::from([(origin.artifact.path.clone(), stale)]);
    let mut t = observed();
    t.file(4, &event(&other), ctx, &recorded).unwrap();
    t.file(10, &event(&other), ctx, &recorded).unwrap();
    let refused = t.file(4, &event(origin), ctx, &recorded).unwrap_err();
    assert!(refused.contains("after it changed"), "{refused}");
    t.refuse(refused);
    assert!(!made_before_tracking(&t, &unclaimed));
    // An unrecorded read in a session not fully observed: Failed.
    let mut t = Transcript::default();
    t.file(4, &event(&other), ctx, &none).unwrap();
    t.file(10, &event(&other), ctx, &none).unwrap();
    assert!(!made_before_tracking(&t, &unclaimed));
    // An unrecorded read still open at the end: Failed.
    let mut t = observed();
    t.file(4, &event(&other), ctx, &none).unwrap();
    assert!(!made_before_tracking(&t, &unclaimed));
}

#[cfg(test)]
pub(super) fn check_probe_refusals(ctx: &Context, origin: &SramOrigin) {
    use std::os::unix::ffi::OsStrExt;
    fn event(origin: &SramOrigin, flags: u32, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(4u32.to_le_bytes());
        out.extend(flags.to_le_bytes());
        out.extend(1u64.to_le_bytes());
        let s = &origin.artifact.stamp;
        for n in [
            s.device,
            s.inode,
            s.size,
            s.modified as u64,
            s.modified_ns as u64,
            s.changed as u64,
            s.changed_ns as u64,
            s.links,
            s.mode as u64,
            s.uid as u64,
        ] {
            out.extend(n.to_le_bytes());
        }
        let path = origin.artifact.path.as_os_str().as_bytes();
        out.extend((path.len() as u32).to_le_bytes());
        out.extend(path);
        out.extend((bytes.len() as u32).to_le_bytes());
        out.extend(bytes);
        out
    }
    let eligible = BTreeMap::from([(origin.artifact.path.clone(), origin.clone())]);
    let bytes = fs::read(&origin.artifact.path).unwrap();
    assert!(bytes.len() > 20);
    let open = || {
        let mut t = Transcript::default();
        t.file(4, &event(origin, 1, &[]), ctx, &eligible).unwrap();
        t
    };
    let mut t = open();
    t.file(5, &event(origin, 1, &bytes[..20]), ctx, &eligible)
        .unwrap();
    assert!(t.read_verified.is_empty());
    t.file(5, &event(origin, 1, &bytes), ctx, &eligible)
        .unwrap();
    t.file(
        5,
        &event(origin, bytes.len() as u32 + 1, &[]),
        ctx,
        &eligible,
    )
    .unwrap();
    assert!(t.read_paths.is_subset(&t.read_verified));
    let mut wrong = bytes[..20].to_vec();
    wrong[0] ^= 1;
    let mut t = open();
    t.file(5, &event(origin, 1, &wrong), ctx, &eligible)
        .unwrap();
    assert!(
        t.file(5, &event(origin, 1, &bytes), ctx, &eligible)
            .is_err()
    );
    let mut t = open();
    t.file(5, &event(origin, 1, &bytes), ctx, &eligible)
        .unwrap();
    assert!(
        t.file(5, &event(origin, 1, &wrong), ctx, &eligible)
            .is_err()
    );
    let mut wrong_full = bytes.clone();
    wrong_full[20] ^= 1;
    assert!(
        open()
            .file(5, &event(origin, 1, &wrong_full), ctx, &eligible)
            .is_err()
    );
    assert!(
        open()
            .file(
                5,
                &event(origin, bytes.len() as u32 + 1, &[0]),
                ctx,
                &eligible
            )
            .is_err()
    );
    assert!(
        open()
            .file(5, &event(origin, 0, &bytes), ctx, &eligible)
            .is_err()
    );
    let mut changed = origin.clone();
    changed.artifact.stamp.changed_ns += 1;
    assert!(
        open()
            .file(5, &event(&changed, 1, &bytes), ctx, &eligible)
            .is_err()
    );
    let mut t = open();
    t.file(
        5,
        &event(origin, bytes.len() as u32 + 1, &[]),
        ctx,
        &eligible,
    )
    .unwrap();
    assert!(t.read_verified.is_empty(), "EOF alone cannot attest a read");
}
