//! Whether a game file's data can be had right now, answered within a fixed
//! time. The Rust form of `tools/remote_source_probe/probe.py`.
//!
//! A remote-backed file (debrid, Usenet, WebDAV, an archive mounted over one
//! of them) can still be listed after its data has gone: `stat` answers and
//! the first read hangs for half a minute or more. A read that hangs inside a
//! FUSE mount cannot be interrupted from within the program doing it, so the
//! look and the read happen in a child process that is stopped at the
//! deadline. The caller never touches the file itself.
//!
//! The probe is deliberately tiny: one `stat` and at most
//! [`PROBE_READ_BYTES`] from the start of the file. Only the start is read,
//! because a read further in from a compressed archive member would make the
//! mount fetch everything before it. It is never a bulk read.

use crate::save_library::storage::{Mounts, Storage};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// First argument that makes an EmuWiz executable the probe's reader.
pub const HELPER_ARGUMENT: &str = "--emuwiz-internal-source-probe-v1";
/// The most one probe ever reads from the file.
pub const PROBE_READ_BYTES: usize = 4096;
const ANSWER: &str = "EMUWIZ-SOURCE-PROBE ";
/// The whole probe ends by this, whatever the storage does.
const DEADLINE: Duration = Duration::from_secs(4);
/// An answer slower than this is usable but worth saying so.
const SLOW_AFTER: Duration = Duration::from_millis(1500);
/// How long a stopped reader is waited for before it is set aside.
const GRACE: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(10);
const MAX_ANSWER: u64 = 1024;
/// With this many readers on one mount not yet ended (running, or stopped
/// and not let go by the kernel), no more are started on that mount.
pub const MAX_PER_MOUNT: usize = 3;
/// With this many readers set aside on all mounts together, a mount that
/// has stuck readers of its own gets no more; one that has none is still
/// checked.
pub const MAX_ALIVE: usize = 12;
/// The mode word that makes the reader hand over a file's content.
const READ_MODE: &str = "read-bytes";
/// The most a bounded read is ever asked for.
pub const MAX_READ_BYTES: usize = 32 * 1024 * 1024;
/// A bounded read's deadline grows from the probe's by one second per this
/// many bytes asked for...
const READ_BYTES_PER_SECOND: f64 = 1024.0 * 1024.0;
/// ...and never past this.
const READ_CEILING: Duration = Duration::from_secs(20);
/// Room in the parent for the reader's own lines around the content.
const READ_SLACK: usize = 4096;
/// The program a live probe runs: the running image itself, whatever has
/// since been put at the path it was started from.
const RUNNING_IMAGE: &str = "/proc/self/exe";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Availability {
    /// The data answered promptly.
    Available,
    /// The data answered, but slowly: playable, expect waits.
    Slow,
    /// Nothing is there, or the storage itself gave no answer or an error.
    Unavailable,
    /// The file is still listed but its data is not delivered: the mark of
    /// remote content that has aged out and has to be fetched again.
    AgedOut,
    /// Not looked at: earlier readers on the same storage have not ended,
    /// which a storage that answers never causes. Not playable either.
    NotChecked,
}

impl Availability {
    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "Available",
            Self::Slow => "Available, slow",
            Self::Unavailable => "Unavailable",
            Self::AgedOut => "Listed, not delivering",
            Self::NotChecked => "Not checked",
        }
    }

    /// Whether a game may be started from this source now.
    pub fn playable(self) -> bool {
        matches!(self, Self::Available | Self::Slow)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub availability: Availability,
    /// Where the mount table says the file is kept.
    pub storage: Storage,
    pub elapsed: Duration,
    /// Bytes of the file the probe read: never above [`PROBE_READ_BYTES`].
    pub bytes_read: u64,
    /// False when a stopped reader had not ended yet. It is then reaped by a
    /// thread of its own as soon as the kernel lets it go.
    pub reader_ended: bool,
    /// One plain sentence saying what was seen.
    pub detail: String,
}

/// How readers are started and stopped. Production runs this executable
/// again; tests run stand-ins.
#[derive(Clone)]
pub struct SourceProber {
    pub program: PathBuf,
    /// Arguments before the file.
    pub leading: Vec<OsString>,
    pub environment: Vec<(OsString, OsString)>,
    pub deadline: Duration,
    pub slow_after: Duration,
    grace: Duration,
    /// Stops a reader at the deadline.
    stop: fn(&mut Child),
    ledger: Arc<Ledger>,
}

/// Kills the reader and everything it started.
fn stop_reader(child: &mut Child) {
    let _ = child.kill();
    // SAFETY: the child's own group (`process_group(0)` when started), and
    // the child is not reaped yet, so the id is still its own.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
}

/// Readers started and not yet ended, per mount (its mount-table id; `None`
/// for a path on no listed non-local mount). One for the whole process, so
/// every prober counts against the same caps.
#[derive(Debug, Default)]
struct Ledger {
    mounts: Mutex<HashMap<Option<u64>, Count>>,
}

/// One mount's readers: all not yet ended, and of those the ones set aside
/// because they would not end at their deadline.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Count {
    alive: usize,
    stuck: usize,
}

static LEDGER: LazyLock<Arc<Ledger>> = LazyLock::new(Arc::default);

/// One reader counted in the ledger until this is dropped.
#[derive(Debug)]
struct Slot {
    ledger: Arc<Ledger>,
    mount: Option<u64>,
    stuck: bool,
}

/// Why a reader was not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Full {
    /// Readers on this mount not yet ended, and of those set aside.
    here: Count,
    /// Readers set aside on every mount.
    stuck_everywhere: usize,
}

impl Ledger {
    /// Counts one more reader on `mount`, in the same step as the check, or
    /// refuses. A mount never has more than [`MAX_PER_MOUNT`] readers. The
    /// whole process holds back once [`MAX_ALIVE`] readers are set aside,
    /// but only on mounts that have stuck readers of their own: storage
    /// that has not hung is always checked.
    fn reserve(self: &Arc<Self>, mount: Option<u64>) -> Result<Slot, Full> {
        let mut mounts = self.mounts.lock().unwrap_or_else(PoisonError::into_inner);
        let here = mounts.get(&mount).copied().unwrap_or_default();
        let stuck_everywhere: usize = mounts.values().map(|count| count.stuck).sum();
        if here.alive >= MAX_PER_MOUNT || (here.stuck > 0 && stuck_everywhere >= MAX_ALIVE) {
            return Err(Full {
                here,
                stuck_everywhere,
            });
        }
        mounts.entry(mount).or_default().alive += 1;
        Ok(Slot {
            ledger: Arc::clone(self),
            mount,
            stuck: false,
        })
    }

    fn total(&self) -> usize {
        let mounts = self.mounts.lock().unwrap_or_else(PoisonError::into_inner);
        mounts.values().map(|count| count.alive).sum()
    }
}

impl Slot {
    /// Its reader would not end at its deadline.
    fn set_stuck(&mut self) {
        if !self.stuck {
            self.stuck = true;
            let mut mounts = self
                .ledger
                .mounts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            mounts.entry(self.mount).or_default().stuck += 1;
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut mounts = self
            .ledger
            .mounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = mounts.get_mut(&self.mount) {
            count.alive = count.alive.saturating_sub(1);
            if self.stuck {
                count.stuck = count.stuck.saturating_sub(1);
            }
            if count.alive == 0 {
                mounts.remove(&self.mount);
            }
        }
    }
}

/// What a refusal says: true for whichever cap was met.
fn refusal_detail(full: Full) -> String {
    if full.here.alive >= MAX_PER_MOUNT {
        format!(
            "Not checked: {} earlier checks of this storage have not ended.",
            full.here.alive
        )
    } else {
        format!(
            "Not checked: {} earlier checks of this storage, and {} of all storage, have not ended.",
            full.here.stuck, full.stuck_everywhere
        )
    }
}

impl SourceProber {
    pub fn new(program: PathBuf, leading: Vec<OsString>) -> Self {
        Self {
            program,
            leading,
            environment: Vec::new(),
            deadline: DEADLINE,
            slow_after: SLOW_AFTER,
            grace: GRACE,
            stop: stop_reader,
            ledger: Arc::clone(&LEDGER),
        }
    }

    /// Runs the running image again (through `/proc/self/exe`, so a binary
    /// replaced or rolled back on disk mid-session is never what starts).
    pub fn live() -> Self {
        Self::new(RUNNING_IMAGE.into(), vec![HELPER_ARGUMENT.into()])
    }

    /// Counts this prober's readers apart from the rest of the process, so
    /// tests running side by side never meet each other's caps.
    pub fn with_own_ledger(mut self) -> Self {
        self.ledger = Arc::default();
        self
    }

    /// Leaves a stopped reader running, as the kernel does with one a hung
    /// FUSE server holds: for tests of readers that will not end. `grace`
    /// is how long each is then waited for before it is set aside.
    pub fn with_readers_the_kernel_keeps(mut self, grace: Duration) -> Self {
        self.stop = |_| {};
        self.grace = grace;
        self
    }

    /// Readers started and not yet ended, on every mount, counted in this
    /// prober's ledger (the whole process's, unless it has its own).
    pub fn stuck(&self) -> usize {
        self.ledger.total()
    }

    /// Probes `path` unless the mount table says it is on this machine's own
    /// disks, where the ordinary file checks already answer at once. Reads
    /// the mount table only to decide; blocks no longer than the deadline
    /// and a short grace.
    pub fn probe(&self, path: &Path) -> ProbeResult {
        let place = Mounts::live().place(path);
        let storage = place.storage;
        if storage == Storage::Local {
            return ProbeResult {
                availability: Availability::Available,
                storage,
                elapsed: Duration::ZERO,
                bytes_read: 0,
                reader_ended: true,
                detail: "On this computer's own disks; not probed.".into(),
            };
        }
        self.probe_on(path, storage, place.mount_id)
    }

    /// Probes `path` whatever its storage, which is only reported. Its
    /// readers count against the mount the mount table puts it on.
    pub fn probe_as(&self, path: &Path, storage: Storage) -> ProbeResult {
        self.probe_on(path, storage, Mounts::live().place(path).mount_id)
    }

    fn probe_on(&self, path: &Path, storage: Storage, mount: Option<u64>) -> ProbeResult {
        let started = Instant::now();
        let result = |availability, bytes_read, reader_ended, detail: &str| ProbeResult {
            availability,
            storage,
            elapsed: started.elapsed(),
            bytes_read,
            reader_ended,
            detail: detail.into(),
        };
        let run = match self.run_reader(&[], path, mount, self.deadline, MAX_ANSWER as usize) {
            Started::Ran(run) => run,
            Started::Refused(detail) => {
                return result(Availability::NotChecked, 0, true, detail.as_str());
            }
            // Still reachable with `/proc/self/exe`: no process to spare
            // (EAGAIN, ENOMEM), no /proc, or EmuWiz ending while it forks.
            // None of that says anything about the storage, and holding a
            // game back for it would refuse every remote game at once, so
            // the game is tried as it was before this check existed. Only a
            // wait is at stake: nothing of the game is written by Play.
            Started::NoReader => {
                return result(
                    Availability::Available,
                    0,
                    true,
                    "Not probed: the check could not be started.",
                );
            }
        };
        let said = said(&run.output);
        let (availability, bytes_read, detail) = classify(&said, run.finished, run.elapsed, self);
        ProbeResult {
            availability,
            storage,
            elapsed: run.elapsed,
            bytes_read,
            reader_ended: run.reader_ended,
            detail: detail.into(),
        }
    }

    /// The content of `path`, all of it and at most `max_bytes`, or why
    /// not. A file on this computer's own disks is read here, as [`probe`]
    /// leaves it alone. Anything else is read by the same child reader as a
    /// probe, against the same per-mount budget, and stopped at a deadline
    /// that grows with `max_bytes` up to a fixed ceiling. A file larger than
    /// `max_bytes` is refused, never cut short.
    ///
    /// [`probe`]: Self::probe
    pub fn read_bounded(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, ReadRefusal> {
        let place = Mounts::live().place(path);
        if place.storage == Storage::Local {
            return read_local(path, max_bytes);
        }
        self.read_on(path, max_bytes, place.storage, place.mount_id)
    }

    /// A bounded read of `path` as if it were kept on `storage`: the read
    /// twin of [`probe_as`](Self::probe_as). Anything but local storage is
    /// read by the child reader, against the same per-mount budget as every
    /// probe and read. For callers that already know the storage, and tests.
    pub fn read_as(
        &self,
        path: &Path,
        max_bytes: usize,
        storage: Storage,
    ) -> Result<Vec<u8>, ReadRefusal> {
        if storage == Storage::Local {
            return read_local(path, max_bytes);
        }
        self.read_on(
            path,
            max_bytes,
            storage,
            Mounts::live().place(path).mount_id,
        )
    }

    /// The deadline for a bounded read of up to `max_bytes`.
    pub fn read_deadline(&self, max_bytes: usize) -> Duration {
        (self.deadline + Duration::from_secs_f64(max_bytes as f64 / READ_BYTES_PER_SECOND))
            .min(READ_CEILING)
    }

    fn read_on(
        &self,
        path: &Path,
        max_bytes: usize,
        storage: Storage,
        mount: Option<u64>,
    ) -> Result<Vec<u8>, ReadRefusal> {
        let started = Instant::now();
        let refuse = |availability, reader_ended, detail: &str| {
            ReadRefusal::Storage(ProbeResult {
                availability,
                storage,
                elapsed: started.elapsed(),
                bytes_read: 0,
                reader_ended,
                detail: detail.into(),
            })
        };
        if max_bytes > MAX_READ_BYTES {
            return Err(ReadRefusal::TooLarge {
                size: max_bytes as u64,
                max: MAX_READ_BYTES,
            });
        }
        let mode = [OsString::from(READ_MODE), max_bytes.to_string().into()];
        let run = match self.run_reader(
            &mode,
            path,
            mount,
            self.read_deadline(max_bytes),
            max_bytes + READ_SLACK,
        ) {
            Started::Ran(run) => run,
            Started::Refused(detail) => {
                return Err(refuse(Availability::NotChecked, true, detail.as_str()));
            }
            // Unlike a probe, nothing can be handed over without a reader.
            Started::NoReader => {
                return Err(refuse(
                    Availability::Unavailable,
                    true,
                    "Not read: the reader could not be started.",
                ));
            }
        };
        if run.overflowed {
            return Err(refuse(
                Availability::Unavailable,
                run.reader_ended,
                "The reader handed over more than was asked for.",
            ));
        }
        let (head, content) = split_content(&run.output);
        let said = said(head);
        if !run.finished {
            return Err(if said.listed {
                refuse(
                    Availability::AgedOut,
                    run.reader_ended,
                    "The file is listed, but its data did not arrive in time.",
                )
            } else {
                refuse(
                    Availability::Unavailable,
                    run.reader_ended,
                    "The storage did not answer in time.",
                )
            });
        }
        if let Some(size) = said.too_large {
            return Err(ReadRefusal::TooLarge {
                size,
                max: max_bytes,
            });
        }
        // Less (or more) than the file is listed at is never handed over
        // as the file.
        let delivered = said
            .short
            .or_else(|| content.map(|bytes| bytes.len() as u64));
        if let (Some(listed), Some(delivered)) = (said.size, delivered)
            && listed != delivered
        {
            return Err(refuse(
                Availability::AgedOut,
                true,
                &format!(
                    "The file is listed at {listed} bytes, but the storage delivered {delivered}."
                ),
            ));
        }
        if said.short.is_some() {
            return Err(refuse(
                Availability::AgedOut,
                true,
                "The storage delivered less of the file than it lists.",
            ));
        }
        match content {
            Some(bytes) if bytes.len() <= max_bytes => Ok(bytes.to_vec()),
            Some(bytes) => Err(ReadRefusal::TooLarge {
                size: bytes.len() as u64,
                max: max_bytes,
            }),
            None if said.absent => Err(refuse(
                Availability::Unavailable,
                true,
                "The file is not there.",
            )),
            None if said.folder => Err(refuse(
                Availability::Unavailable,
                true,
                "That is a folder, not a file.",
            )),
            None => Err(refuse(
                Availability::Unavailable,
                true,
                "The file could not be read in full.",
            )),
        }
    }

    /// Starts a reader for `path` (after `mode`) against `mount`'s budget,
    /// takes in what it writes (at most `cap` bytes) while it runs, and
    /// stops it at `deadline`. A reader that will not end is set aside,
    /// still counted, until it does.
    fn run_reader(
        &self,
        mode: &[OsString],
        path: &Path,
        mount: Option<u64>,
        deadline: Duration,
        cap: usize,
    ) -> Started {
        let started = Instant::now();
        let slot = match self.ledger.reserve(mount) {
            Ok(slot) => slot,
            Err(full) => return Started::Refused(refusal_detail(full)),
        };
        let parent = std::process::id();
        let mut command = Command::new(&self.program);
        command
            .args(&self.leading)
            .args(mode)
            .arg(path)
            .envs(self.environment.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);
        // SAFETY: only async-signal-safe calls. The reader ends with EmuWiz.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        let Ok(mut child) = command.spawn() else {
            return Started::NoReader;
        };
        let mut output = Output::new(child.stdout.take(), cap);
        let finished = loop {
            // Taken in as it comes: a reader with more to say than the
            // pipe holds would otherwise wait on the parent for ever.
            output.take_in();
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break true,
                Ok(None) if started.elapsed() >= deadline => break false,
                Ok(None) => std::thread::sleep(POLL),
            }
        };
        let elapsed = started.elapsed();
        let reader_ended = finished || self.put_away(&mut child);
        output.take_in();
        if !reader_ended {
            self.set_aside(child, slot);
        }
        let (output, overflowed) = output.into_bytes();
        Started::Ran(Run {
            finished,
            elapsed,
            reader_ended,
            output,
            overflowed,
        })
    }

    /// Stops a reader and waits a short grace for it to end.
    fn put_away(&self, child: &mut Child) -> bool {
        (self.stop)(child);
        let until = Instant::now() + self.grace;
        loop {
            match child.try_wait() {
                Ok(None) if Instant::now() < until => std::thread::sleep(POLL),
                Ok(None) => return false,
                _ => return true,
            }
        }
    }

    /// The kernel does not let even a killed process go while a FUSE server
    /// sits on its request: a thread of its own reaps it when it does end.
    /// It stays counted against its mount until it is reaped.
    fn set_aside(&self, mut child: Child, mut slot: Slot) {
        slot.set_stuck();
        let slot = Arc::new(slot);
        let held = Arc::clone(&slot);
        let reaper = std::thread::Builder::new()
            .name("source-probe-reap".into())
            .spawn(move || {
                let _ = child.wait();
                drop(held);
            });
        if reaper.is_err() {
            // Without a thread it stays counted, and is reaped with EmuWiz.
            std::mem::forget(slot);
        }
    }
}

/// Why a bounded read handed nothing over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadRefusal {
    /// Larger than the caller allowed (or a request above
    /// [`MAX_READ_BYTES`]): nothing is returned, nothing is cut short.
    TooLarge { size: u64, max: usize },
    /// The storage did not hand it over: the same answer a probe gives,
    /// [`Availability::NotChecked`] included when the budget is spent.
    Storage(ProbeResult),
}

/// A reader started, or why not.
enum Started {
    Ran(Run),
    /// The budget is spent: the detail says whose.
    Refused(String),
    /// No reader could be started.
    NoReader,
}

struct Run {
    finished: bool,
    elapsed: Duration,
    reader_ended: bool,
    output: Vec<u8>,
    /// The reader wrote more than it was allowed to.
    overflowed: bool,
}

/// What a reader writes, taken in without ever waiting for more.
struct Output {
    pipe: Option<std::process::ChildStdout>,
    bytes: Vec<u8>,
    cap: usize,
    /// More came than `cap`: what was kept is not trusted.
    overflowed: bool,
}

impl Output {
    fn new(pipe: Option<std::process::ChildStdout>, cap: usize) -> Self {
        let pipe = pipe.filter(|pipe| {
            // SAFETY: a descriptor this struct owns.
            unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) != -1 }
        });
        Self {
            pipe,
            bytes: Vec::new(),
            cap,
            overflowed: false,
        }
    }

    fn take_in(&mut self) {
        let Some(pipe) = self.pipe.as_mut() else {
            return;
        };
        let mut buffer = [0u8; 64 * 1024];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => {
                    self.pipe = None;
                    return;
                }
                Ok(count) => {
                    let room = self.cap.saturating_sub(self.bytes.len());
                    self.overflowed |= count > room;
                    self.bytes.extend_from_slice(&buffer[..count.min(room)]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }

    /// The first `cap` bytes, and whether more came.
    fn into_bytes(self) -> (Vec<u8>, bool) {
        (self.bytes, self.overflowed)
    }
}

/// The reader's own lines, and the content it handed over: exactly the
/// length it announced, followed by its closing line.
fn split_content(output: &[u8]) -> (&[u8], Option<&[u8]>) {
    let marker = format!("\n{ANSWER}bytes ");
    let Some(at) = output
        .windows(marker.len())
        .position(|window| window == marker.as_bytes())
    else {
        return (output, None);
    };
    let head = &output[..at];
    let rest = &output[at + marker.len()..];
    let content = rest.iter().position(|byte| *byte == b'\n').and_then(|end| {
        let length: usize = std::str::from_utf8(&rest[..end]).ok()?.parse().ok()?;
        let body = &rest[end + 1..];
        let closing = format!("\n{ANSWER}end\n");
        (body.len() >= length && body[length..].starts_with(closing.as_bytes()))
            .then(|| &body[..length])
    });
    (head, content)
}

/// What the reader got to say before it ended or was stopped.
#[derive(Debug, Default, PartialEq, Eq)]
struct Said {
    listed: bool,
    folder: bool,
    empty: bool,
    absent: bool,
    read: Option<u64>,
    too_large: Option<u64>,
    /// The length the reader listed a regular file at.
    size: Option<u64>,
    /// A regular file whose read ended before its listed length.
    short: Option<u64>,
    failed: bool,
}

/// The reader's lines among what it wrote.
fn said(bytes: &[u8]) -> Said {
    let mut said = Said::default();
    for line in String::from_utf8_lossy(bytes).lines() {
        let Some(word) = line.strip_prefix(ANSWER) else {
            continue;
        };
        match word.split_once(' ') {
            Some(("listed", size)) => {
                said.listed = true;
                said.empty = size == "0";
                said.size = size.parse().ok();
            }
            Some(("short", count)) => {
                said.short = count.parse().ok();
                said.failed |= said.short.is_none();
            }
            Some(("too-large", size)) => {
                said.too_large = size.parse().ok();
                said.failed |= said.too_large.is_none();
            }
            Some(("read", count)) => {
                said.read = count
                    .parse()
                    .ok()
                    .filter(|count| *count <= PROBE_READ_BYTES as u64);
                said.failed |= said.read.is_none();
            }
            None if word == "folder" => said.folder = true,
            // Listed, but not a regular file: no length to hold it to.
            None if word == "stream" => said.listed = true,
            None if word == "absent" => said.absent = true,
            _ => said.failed = true,
        }
    }
    said
}

fn classify(
    said: &Said,
    finished: bool,
    elapsed: Duration,
    prober: &SourceProber,
) -> (Availability, u64, &'static str) {
    let answered = |bytes| {
        if elapsed > prober.slow_after {
            (
                Availability::Slow,
                bytes,
                "The storage answered, but slowly.",
            )
        } else {
            (Availability::Available, bytes, "The storage answered.")
        }
    };
    if !finished {
        return if said.listed {
            (
                Availability::AgedOut,
                0,
                "The file is listed, but its data did not arrive in time.",
            )
        } else {
            (
                Availability::Unavailable,
                0,
                "The storage did not answer in time.",
            )
        };
    }
    match said {
        Said { folder: true, .. } => answered(0),
        Said {
            listed: true,
            empty: true,
            failed: false,
            ..
        } => answered(0),
        Said {
            listed: true,
            read: Some(0),
            ..
        } => (
            Availability::AgedOut,
            0,
            "The file is listed, but the storage delivered none of its data.",
        ),
        Said {
            listed: true,
            read: Some(bytes),
            ..
        } => answered(*bytes),
        Said { listed: true, .. } => (
            Availability::Unavailable,
            0,
            "The file is listed, but reading it failed.",
        ),
        Said { absent: true, .. } => (Availability::Unavailable, 0, "The file is not there."),
        _ => (
            Availability::Unavailable,
            0,
            "The storage could not be read.",
        ),
    }
}

/// When this process was started as the probe's reader: reads and exits.
/// Call it first in `main`, beside the other child dispatches and before any
/// writer, seal, database or configuration work. The reader needs none of
/// it, nothing it registered would be released (it ends with
/// `process::exit`), and every moment spent on it counts against the
/// probe's deadline.
pub fn dispatch_if_probe_child() {
    let mut arguments = std::env::args_os().skip(1);
    if arguments
        .next()
        .is_some_and(|first| first == HELPER_ARGUMENT)
    {
        let rest: Vec<OsString> = arguments.collect();
        std::process::exit(run_helper(&rest).is_err() as i32);
    }
}

/// The reader itself: one file. Says what it sees as it goes, so a reader
/// stopped in the middle has still said how far it got.
pub fn run_helper(arguments: &[OsString]) -> Result<(), String> {
    let path = match arguments {
        [path] => path,
        [mode, max, path] if mode == READ_MODE => {
            let max = max
                .to_str()
                .and_then(|max| max.parse().ok())
                .filter(|max| *max <= MAX_READ_BYTES)
                .ok_or("wrong arguments")?;
            return hand_over(Path::new(path), max);
        }
        _ => return Err("wrong arguments".into()),
    };
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return say("absent"),
        Err(_) => return say("unreadable"),
    };
    if metadata.is_dir() {
        return say("folder");
    }
    say(&format!("listed {}", metadata.len()))?;
    if metadata.is_file() && metadata.len() == 0 {
        return Ok(());
    }
    let mut buffer = [0u8; PROBE_READ_BYTES];
    let mut got = 0;
    let read = std::fs::File::open(path).and_then(|mut file| {
        // Short reads are usual on FUSE: fill up to the budget, never past it.
        while got < buffer.len() {
            match file.read(&mut buffer[got..])? {
                0 => break,
                count => got += count,
            }
        }
        Ok(())
    });
    match read {
        Ok(()) => say(&format!("read {got}")),
        Err(_) if got > 0 => say(&format!("read {got}")),
        Err(_) => say("unreadable"),
    }
}

/// Says a line of the reader's own, on a line of its own whatever was
/// written before it.
fn say(text: &str) -> Result<(), String> {
    let mut out = io::stdout().lock();
    write!(out, "\n{ANSWER}{text}\n")
        .and_then(|()| out.flush())
        .map_err(|error| error.to_string())
}

/// The reader for a bounded read: the whole file, at most `max` bytes, or
/// a line saying why not. Says the length, the bytes, then a closing line,
/// so a reader stopped part-way is never taken for a short file.
fn hand_over(path: &Path, max: usize) -> Result<(), String> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return say("absent"),
        Err(_) => return say("unreadable"),
    };
    if metadata.is_dir() {
        return say("folder");
    }
    if metadata.len() > max as u64 {
        return say(&format!("too-large {}", metadata.len()));
    }
    let regular = metadata.is_file();
    if regular {
        say(&format!("listed {}", metadata.len()))?;
    } else {
        say("stream")?;
    }
    let mut bytes = Vec::new();
    let read = std::fs::File::open(path)
        .and_then(|file| file.take(max as u64 + 1).read_to_end(&mut bytes));
    if read.is_err() {
        return say("unreadable");
    }
    if bytes.len() > max {
        return say(&format!("too-large {}", bytes.len()));
    }
    // A regular file is all of its listed length or nothing: a read that
    // ends early is never handed over as the whole file.
    if regular && bytes.len() as u64 != metadata.len() {
        return say(&format!("short {}", bytes.len()));
    }
    say(&format!("bytes {}", bytes.len()))?;
    let mut out = io::stdout().lock();
    out.write_all(&bytes)
        .and_then(|()| write!(out, "\n{ANSWER}end\n"))
        .and_then(|()| out.flush())
        .map_err(|error| error.to_string())
}

/// A bounded read of a file on this computer's own disks.
fn read_local(path: &Path, max: usize) -> Result<Vec<u8>, ReadRefusal> {
    let refuse = |detail: &str| {
        ReadRefusal::Storage(ProbeResult {
            availability: Availability::Unavailable,
            storage: Storage::Local,
            elapsed: Duration::ZERO,
            bytes_read: 0,
            reader_ended: true,
            detail: detail.into(),
        })
    };
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(refuse("The file is not there."));
        }
        Err(_) => return Err(refuse("The file could not be read.")),
    };
    if metadata.is_dir() {
        return Err(refuse("That is a folder, not a file."));
    }
    if metadata.len() > max as u64 {
        return Err(ReadRefusal::TooLarge {
            size: metadata.len(),
            max,
        });
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(max as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| refuse("The file could not be read."))?;
    if bytes.len() > max {
        return Err(ReadRefusal::TooLarge {
            size: bytes.len() as u64,
            max,
        });
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Not a test normally; the reader when a test starts it.
    #[test]
    fn helper_entry() {
        if std::env::var_os("EMUWIZ_SOURCE_PROBE_CHILD").is_some() {
            // The reader's own arguments follow the test runner's.
            let arguments: Vec<OsString> = std::env::args_os().collect();
            let at = arguments
                .iter()
                .position(|argument| argument == "--test-threads=1")
                .unwrap();
            run_helper(&arguments[at + 1..]).unwrap();
        }
    }

    /// The real reader, through this test program.
    fn real() -> SourceProber {
        let mut prober = SourceProber::new(
            std::env::current_exe().unwrap(),
            [
                "--exact",
                "source_availability::tests::helper_entry",
                "--nocapture",
                "--test-threads=1",
            ]
            .map(OsString::from)
            .to_vec(),
        );
        prober
            .environment
            .push(("EMUWIZ_SOURCE_PROBE_CHILD".into(), "1".into()));
        prober.with_own_ledger()
    }

    /// A pipe nobody writes to: listed at once, and opening it for reading
    /// blocks in the kernel for ever, as an aged-out remote file's read does.
    fn stalling(dir: &Path) -> PathBuf {
        let pipe = dir.join("aged-out.bin");
        let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
        assert!(made.success());
        pipe
    }

    /// A stand-in reader that writes `lines`, then hangs if `hang`.
    fn says(dir: &Path, lines: &str, hang: bool) -> SourceProber {
        let pipe = dir.join("pipe");
        if hang && !pipe.exists() {
            assert!(
                Command::new("mkfifo")
                    .arg(&pipe)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let script = if hang {
            "echo $$ >> \"$1\"; printf '%s' \"$0\"; exec 3< \"$2\""
        } else {
            "printf '%s' \"$0\""
        };
        SourceProber::new(
            "/bin/sh".into(),
            vec![
                "-c".into(),
                script.into(),
                lines.into(),
                dir.join("pids").into(),
                pipe.into(),
            ],
        )
        .with_own_ledger()
    }

    fn running(dir: &Path) -> Vec<i32> {
        fs::read_to_string(dir.join("pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.parse().ok())
            .filter(|pid| Path::new(&format!("/proc/{pid}")).exists())
            .collect()
    }

    #[test]
    fn a_file_that_answers_is_available_and_only_its_start_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("game.bin");
        fs::write(&file, vec![7u8; 3 * PROBE_READ_BYTES]).unwrap();
        let before = fs::metadata(&file).unwrap().modified().unwrap();
        let result = real().probe_as(&file, Storage::Remote);
        assert_eq!(result.availability, Availability::Available, "{result:?}");
        assert_eq!(result.bytes_read, PROBE_READ_BYTES as u64);
        assert!(result.reader_ended);
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), before);

        let small = dir.path().join("small.bin");
        fs::write(&small, b"abc").unwrap();
        let result = real().probe_as(&small, Storage::Remote);
        assert_eq!(
            (result.availability, result.bytes_read),
            (Availability::Available, 3)
        );
    }

    #[test]
    fn folders_empty_files_and_missing_files_need_no_read() {
        let dir = tempfile::tempdir().unwrap();
        let prober = real();
        let folder = prober.probe_as(dir.path(), Storage::Remote);
        assert_eq!(
            (folder.availability, folder.bytes_read),
            (Availability::Available, 0)
        );
        let empty = dir.path().join("empty");
        fs::write(&empty, b"").unwrap();
        assert_eq!(
            prober.probe_as(&empty, Storage::Remote).availability,
            Availability::Available
        );
        let missing = prober.probe_as(&dir.path().join("gone"), Storage::Remote);
        assert_eq!(missing.availability, Availability::Unavailable);
        assert_eq!(missing.detail, "The file is not there.");
    }

    #[test]
    fn a_local_file_is_not_probed_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("game.bin");
        fs::write(&file, b"x").unwrap();
        // A reader that cannot be started: it must never be asked for.
        let prober =
            SourceProber::new(dir.path().join("no such program"), Vec::new()).with_own_ledger();
        let result = prober.probe(&file);
        if result.storage == Storage::Local {
            assert_eq!(result.availability, Availability::Available);
            assert_eq!(result.bytes_read, 0);
        } else {
            // A temporary folder the mount table does not call local: asked
            // for, and a check that cannot start never holds a game back.
            assert!(result.detail.starts_with("Not probed"));
        }
    }

    #[test]
    fn a_listed_file_whose_read_stalls_is_aged_out_within_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let file = stalling(dir.path());
        let mut prober = real();
        prober.deadline = Duration::from_millis(600);
        let started = Instant::now();
        let result = prober.probe_as(&file, Storage::Remote);
        let took = started.elapsed();
        assert_eq!(result.availability, Availability::AgedOut, "{result:?}");
        assert_eq!(result.bytes_read, 0);
        assert!(!result.availability.playable());
        // The deadline, the grace and room for a busy machine: never the
        // half minute the read itself would have taken.
        assert!(took < Duration::from_secs(5), "{took:?}");
        // The stopped reader is gone and reaped: nothing is left stuck.
        assert!(result.reader_ended);
        assert_eq!(prober.stuck(), 0);
    }

    #[test]
    fn storage_that_never_answers_is_unavailable_and_its_reader_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let mut prober = says(dir.path(), "", true);
        prober.deadline = Duration::from_millis(400);
        let started = Instant::now();
        let result = prober.probe_as(Path::new("/x"), Storage::Remote);
        assert_eq!(result.availability, Availability::Unavailable, "{result:?}");
        assert_eq!(result.detail, "The storage did not answer in time.");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(result.reader_ended);
        assert!(running(dir.path()).is_empty());

        // Listed, then hung: aged out, from a reader stopped mid-way.
        let mut prober = says(dir.path(), "EMUWIZ-SOURCE-PROBE listed 900\n", true);
        prober.deadline = Duration::from_millis(400);
        let result = prober.probe_as(Path::new("/x"), Storage::Remote);
        assert_eq!(result.availability, Availability::AgedOut, "{result:?}");
        assert!(running(dir.path()).is_empty());
    }

    #[test]
    fn answers_are_classified_and_never_trusted_past_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let probe = |lines: &str| {
            says(dir.path(), lines, false)
                .probe_as(Path::new("/x"), Storage::Remote)
                .availability
        };
        let line = |text: &str| format!("{ANSWER}{text}\n");
        assert_eq!(
            probe(&(line("listed 900") + &line("read 900"))),
            Availability::Available
        );
        // Listed with a size, and not one byte delivered.
        assert_eq!(
            probe(&(line("listed 900") + &line("read 0"))),
            Availability::AgedOut
        );
        assert_eq!(
            probe(&(line("listed 900") + &line("unreadable"))),
            Availability::Unavailable
        );
        assert_eq!(probe(&line("listed 900")), Availability::Unavailable);
        // More than the budget was never read by this reader: not believed.
        assert_eq!(
            probe(&(line("listed 9000") + &line("read 9000"))),
            Availability::Unavailable
        );
        assert_eq!(probe(&line("absent")), Availability::Unavailable);
        assert_eq!(probe(""), Availability::Unavailable);
        assert_eq!(probe("read 900\n"), Availability::Unavailable);

        let mut slow = says(dir.path(), &(line("listed 9") + &line("read 9")), false);
        slow.slow_after = Duration::ZERO;
        let result = slow.probe_as(Path::new("/x"), Storage::Remote);
        assert_eq!(result.availability, Availability::Slow);
        assert!(result.availability.playable());

        // A check that cannot be started says nothing against the storage.
        let missing = SourceProber::new(dir.path().join("no such program"), Vec::new())
            .with_own_ledger()
            .probe_as(Path::new("/x"), Storage::Remote);
        assert!(missing.availability.playable());
        assert!(missing.detail.starts_with("Not probed"));
    }

    #[test]
    fn no_more_readers_start_on_a_mount_while_too_many_there_have_not_ended() {
        let dir = tempfile::tempdir().unwrap();
        let prober = says(dir.path(), "EMUWIZ-SOURCE-PROBE folder\n", false);
        let (hung, healthy) = (Some(41), Some(42));
        let held: Vec<Slot> = (0..MAX_PER_MOUNT)
            .map(|_| prober.ledger.reserve(hung).unwrap())
            .collect();
        let result = prober.probe_on(Path::new("/x"), Storage::Remote, hung);
        assert_eq!(result.availability, Availability::NotChecked);
        assert!(!result.availability.playable());
        assert_eq!(
            result.detail,
            format!("Not checked: {MAX_PER_MOUNT} earlier checks of this storage have not ended.")
        );
        // Another mount is still checked: one hung mount holds back no other.
        assert_eq!(
            prober
                .probe_on(Path::new("/x"), Storage::Remote, healthy)
                .availability,
            Availability::Available
        );
        drop(held);
        assert_eq!(prober.stuck(), 0);
        assert_eq!(
            prober
                .probe_on(Path::new("/x"), Storage::Remote, hung)
                .availability,
            Availability::Available
        );
    }

    #[test]
    fn stuck_readers_everywhere_hold_back_only_storage_that_hung_itself() {
        let ledger = Arc::<Ledger>::default();
        let mut held = Vec::new();
        for mount in 0..4u64 {
            for _ in 0..MAX_PER_MOUNT {
                let mut slot = ledger.reserve(Some(mount)).unwrap();
                slot.set_stuck();
                held.push(slot);
            }
        }
        // Storage that has not hung is checked whatever hangs elsewhere.
        let mut fresh = ledger.reserve(Some(4)).unwrap();
        fresh.set_stuck();
        // Once it hangs too, it waits for the stuck readers everywhere.
        let full = ledger.reserve(Some(4)).unwrap_err();
        assert_eq!(
            refusal_detail(full),
            "Not checked: 1 earlier checks of this storage, and 13 of all storage, have not ended."
        );
        assert!(ledger.reserve(Some(5)).is_ok());
        drop(held);
        drop(fresh);
        assert_eq!(ledger.total(), 0);
        assert!(ledger.reserve(Some(4)).is_ok());
    }

    #[test]
    fn many_healthy_mounts_checked_at_once_all_answer() {
        let prober = SourceProber::new(
            "/bin/sh".into(),
            vec![
                "-c".into(),
                "sleep 0.3; printf 'EMUWIZ-SOURCE-PROBE folder\\n'".into(),
            ],
        )
        .with_own_ledger();
        let mounts = MAX_ALIVE as u64 + 1;
        let barrier = std::sync::Barrier::new(mounts as usize);
        let answers: Vec<ProbeResult> = std::thread::scope(|scope| {
            let looks: Vec<_> = (0..mounts)
                .map(|mount| {
                    let (prober, barrier) = (&prober, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        prober.probe_on(Path::new("/x"), Storage::Remote, Some(100 + mount))
                    })
                })
                .collect();
            looks.into_iter().map(|look| look.join().unwrap()).collect()
        });
        for answer in &answers {
            assert_eq!(answer.availability, Availability::Available, "{answer:?}");
        }
        assert_eq!(prober.stuck(), 0);
    }

    #[test]
    fn the_check_and_the_count_are_one_step() {
        let ledger = Arc::<Ledger>::default();
        let barrier = std::sync::Barrier::new(32);
        let won = std::thread::scope(|scope| {
            let tries: Vec<_> = (0..32)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        ledger.reserve(Some(7)).ok()
                    })
                })
                .collect();
            tries
                .into_iter()
                .filter_map(|t| t.join().unwrap())
                .collect::<Vec<Slot>>()
        });
        assert_eq!(won.len(), MAX_PER_MOUNT);
        drop(won);
        assert_eq!(ledger.total(), 0);
    }

    #[test]
    fn every_prober_counts_against_the_same_readers() {
        // Two probers made apart, as a page refresh and a card would.
        let a = SourceProber::new("/bin/true".into(), Vec::new());
        let b = SourceProber::live();
        assert!(Arc::ptr_eq(&a.ledger, &b.ledger));
        // A mount id no real mount has, so no other test meets it.
        let mount = Some(u64::MAX - 7);
        let held: Vec<Slot> = (0..MAX_PER_MOUNT)
            .map(|_| a.ledger.reserve(mount).unwrap())
            .collect();
        assert_eq!(
            b.probe_on(Path::new("/x"), Storage::Remote, mount)
                .availability,
            Availability::NotChecked
        );
        drop(held);
    }

    #[test]
    fn the_live_reader_is_the_running_image() {
        let live = SourceProber::live();
        assert_eq!(live.program, Path::new("/proc/self/exe"));
        assert_eq!(live.leading, [OsString::from(HELPER_ARGUMENT)]);
    }

    fn pipe_writer(pipe: &Path) -> fs::File {
        fs::OpenOptions::new().write(true).open(pipe).unwrap()
    }

    #[test]
    fn a_bounded_read_hands_over_exactly_the_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let prober = real();
        // Bytes that look like the reader's own lines, and more than a pipe
        // holds at once.
        let mut content = format!("x\n{ANSWER}bytes 3\n{ANSWER}end\n").into_bytes();
        content.extend((0..300_000u32).map(|n| (n % 251) as u8));
        let file = dir.path().join("gamelist.xml");
        fs::write(&file, &content).unwrap();
        let read = prober.read_on(&file, 1 << 20, Storage::Remote, None);
        assert_eq!(read.as_deref(), Ok(content.as_slice()));
        let cue = dir.path().join("game.cue");
        fs::write(&cue, b"FILE \"game.bin\" BINARY\n").unwrap();
        assert_eq!(
            prober.read_on(&cue, 4096, Storage::Remote, None).unwrap(),
            b"FILE \"game.bin\" BINARY\n"
        );
        let empty = dir.path().join("empty.m3u");
        fs::write(&empty, b"").unwrap();
        assert_eq!(
            prober.read_on(&empty, 4096, Storage::Remote, None),
            Ok(Vec::new())
        );
        // On this computer's own disks it is read here, with no reader.
        let unstartable =
            SourceProber::new(dir.path().join("no such program"), Vec::new()).with_own_ledger();
        if Mounts::live().place(&cue).storage == Storage::Local {
            assert_eq!(
                unstartable.read_bounded(&cue, 4096).unwrap(),
                b"FILE \"game.bin\" BINARY\n"
            );
        }
        assert_eq!(prober.stuck(), 0);
    }

    #[test]
    fn more_than_max_bytes_is_refused_never_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big.xml");
        fs::write(&file, vec![b'a'; 5000]).unwrap();
        let too_large = Err(ReadRefusal::TooLarge {
            size: 5000,
            max: 4096,
        });
        assert_eq!(
            real().read_on(&file, 4096, Storage::Remote, None),
            too_large
        );
        assert_eq!(read_local(&file, 4096), too_large);
        assert_eq!(
            real()
                .read_on(&file, 5000, Storage::Remote, None)
                .unwrap()
                .len(),
            5000
        );
        assert!(matches!(
            real().read_on(&file, MAX_READ_BYTES + 1, Storage::Remote, None),
            Err(ReadRefusal::TooLarge { .. })
        ));
        // Missing files and folders say so.
        let missing = real().read_on(&dir.path().join("gone"), 4096, Storage::Remote, None);
        assert!(
            matches!(&missing, Err(ReadRefusal::Storage(r)) if r.detail == "The file is not there."),
            "{missing:?}"
        );
        assert!(matches!(
            real().read_on(dir.path(), 4096, Storage::Remote, None),
            Err(ReadRefusal::Storage(r)) if r.availability == Availability::Unavailable
        ));
    }

    #[test]
    fn the_read_deadline_grows_with_size_up_to_a_ceiling() {
        let prober = real();
        assert!(prober.read_deadline(4096) < prober.deadline + Duration::from_millis(10));
        assert!(prober.read_deadline(4 << 20) > prober.read_deadline(4096));
        assert_eq!(prober.read_deadline(MAX_READ_BYTES), READ_CEILING);
    }

    #[test]
    fn a_stalled_read_ends_at_its_deadline_and_its_reader_stays_counted() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = stalling(dir.path());
        let mut prober = real().with_readers_the_kernel_keeps(Duration::from_millis(50));
        // Room for the reader to start and say the file is listed on a busy
        // machine; the read itself never comes.
        prober.deadline = Duration::from_millis(1000);
        let started = Instant::now();
        let read = prober.read_on(&pipe, 4096, Storage::Remote, Some(5));
        assert!(started.elapsed() < Duration::from_secs(5));
        let Err(ReadRefusal::Storage(result)) = read else {
            panic!("{read:?}");
        };
        assert_eq!(result.availability, Availability::AgedOut, "{result:?}");
        assert!(!result.reader_ended);
        assert_eq!(prober.stuck(), 1);
        // The storage answers: the reader ends and only then is let go.
        drop(pipe_writer(&pipe));
        let until = Instant::now() + Duration::from_secs(20);
        while prober.stuck() > 0 {
            assert!(Instant::now() < until, "the reader is still counted");
            std::thread::sleep(POLL);
        }
    }

    #[test]
    fn reads_and_probes_share_one_budget_and_capacity_returns_when_the_storage_answers() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = stalling(dir.path());
        let answering = dir.path().join("game.cue");
        fs::write(&answering, b"TRACK 01 MODE1/2352\n").unwrap();
        let mut prober = real().with_readers_the_kernel_keeps(Duration::from_millis(50));
        prober.deadline = Duration::from_millis(400);
        let mount = Some(9);
        let mut limited = 0;
        for press in 0..4 * MAX_PER_MOUNT {
            let refused = if press % 2 == 0 {
                match prober.read_on(&pipe, 4096, Storage::Remote, mount) {
                    Err(ReadRefusal::Storage(result)) => result,
                    other => panic!("{other:?}"),
                }
            } else {
                prober.probe_on(&pipe, Storage::Remote, mount)
            };
            assert!(prober.stuck() <= MAX_PER_MOUNT, "{}", prober.stuck());
            if refused.availability == Availability::NotChecked {
                limited += 1;
                assert_eq!(
                    refused.detail,
                    format!(
                        "Not checked: {MAX_PER_MOUNT} earlier checks of this storage have not ended."
                    )
                );
            } else {
                assert!(!refused.reader_ended);
            }
        }
        assert_eq!(prober.stuck(), MAX_PER_MOUNT);
        assert_eq!(limited, 3 * MAX_PER_MOUNT);
        // At the limit a file that would answer is not read either: the
        // budget is the storage's, whatever the file.
        assert!(matches!(
            prober.read_on(&answering, 4096, Storage::Remote, mount),
            Err(ReadRefusal::Storage(r)) if r.availability == Availability::NotChecked
        ));
        // The storage answers: every held reader ends, the room comes back.
        drop(pipe_writer(&pipe));
        let until = Instant::now() + Duration::from_secs(20);
        while prober.stuck() > 0 {
            assert!(Instant::now() < until, "readers still counted");
            std::thread::sleep(POLL);
        }
        assert_eq!(
            prober
                .read_on(&answering, 4096, Storage::Remote, mount)
                .unwrap(),
            b"TRACK 01 MODE1/2352\n"
        );
        assert_eq!(
            prober
                .probe_on(&answering, Storage::Remote, mount)
                .availability,
            Availability::Available
        );
        assert_eq!(prober.stuck(), 0);
    }

    /// One probe of a real file its storage lists but no longer delivers:
    /// the production path (mount table, real reader, real deadline). Reads
    /// at most the probe's few kilobytes of that one path, once.
    #[test]
    #[ignore = "needs a real aged-out remote file"]
    fn a_real_aged_out_file() {
        let Some(file) = std::env::var_os("EMUWIZ_AGED_OUT_FILE").map(PathBuf::from) else {
            return;
        };
        let mut prober = real();
        prober.deadline = DEADLINE;
        let started = Instant::now();
        let result = prober.probe(&file);
        println!(
            "probe: {:?} storage {:?} in {:?} (reader ended {}, {} bytes): {}",
            result.availability,
            result.storage,
            started.elapsed(),
            result.reader_ended,
            result.bytes_read,
            result.detail
        );
        assert!(!result.availability.playable(), "{result:?}");
        assert!(started.elapsed() < DEADLINE + GRACE + Duration::from_secs(2));
    }

    #[test]
    fn read_as_reads_a_stalling_file_through_the_reader_and_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = stalling(dir.path());
        let mut prober = real().with_readers_the_kernel_keeps(Duration::from_millis(50));
        prober.deadline = Duration::from_millis(1000);
        // Read as remote storage: by the reader, never here, so the stall
        // ends at the deadline and the reader stays counted.
        let started = Instant::now();
        let read = prober.read_as(&pipe, 4096, Storage::Remote);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            matches!(&read, Err(ReadRefusal::Storage(r)) if !r.availability.playable() && !r.reader_ended),
            "{read:?}"
        );
        assert_eq!(prober.stuck(), 1);
        drop(pipe_writer(&pipe));
        let until = Instant::now() + Duration::from_secs(20);
        while prober.stuck() > 0 {
            assert!(Instant::now() < until, "the reader is still counted");
            std::thread::sleep(POLL);
        }
        // A writer that answers: the bytes come back whole.
        let writer = {
            let pipe = pipe.clone();
            std::thread::spawn(move || pipe_writer(&pipe).write_all(b"#EXTM3U\ndisc1.cue\n"))
        };
        assert_eq!(
            prober.read_as(&pipe, 4096, Storage::Remote).unwrap(),
            b"#EXTM3U\ndisc1.cue\n"
        );
        writer.join().unwrap().unwrap();
        assert_eq!(prober.stuck(), 0);
    }

    #[test]
    fn a_read_that_ends_before_the_listed_length_is_never_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let read = |lines: String| {
            says(dir.path(), &lines, false).read_on(Path::new("/x"), 4096, Storage::Remote, None)
        };
        // Listed at 900 bytes, three handed over as if complete.
        let short = read(format!(
            "\n{ANSWER}listed 900\n\n{ANSWER}bytes 3\nabc\n{ANSWER}end\n"
        ));
        assert!(
            matches!(&short, Err(ReadRefusal::Storage(r))
                if r.availability == Availability::AgedOut
                    && r.detail == "The file is listed at 900 bytes, but the storage delivered 3."),
            "{short:?}"
        );
        // The reader saying so itself.
        let said_short = read(format!("\n{ANSWER}listed 900\n\n{ANSWER}short 3\n"));
        assert!(
            matches!(&said_short, Err(ReadRefusal::Storage(r)) if r.availability == Availability::AgedOut),
            "{said_short:?}"
        );
        // All of it: handed over.
        assert_eq!(
            read(format!(
                "\n{ANSWER}listed 3\n\n{ANSWER}bytes 3\nabc\n{ANSWER}end\n"
            )),
            Ok(b"abc".to_vec())
        );
        // Not a regular file: no listed length to hold it to.
        assert_eq!(
            read(format!(
                "\n{ANSWER}stream\n\n{ANSWER}bytes 3\nabc\n{ANSWER}end\n"
            )),
            Ok(b"abc".to_vec())
        );
    }
}
