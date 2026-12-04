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
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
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
/// With this many readers that cannot be ended, no more are started.
const MAX_STUCK: usize = 3;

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
}

impl Availability {
    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "Available",
            Self::Slow => "Available, slow",
            Self::Unavailable => "Unavailable",
            Self::AgedOut => "Listed, not delivering",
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
    stuck: Arc<AtomicUsize>,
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
            stuck: Arc::default(),
        }
    }

    /// Runs this executable again.
    pub fn live() -> io::Result<Self> {
        Ok(Self::new(
            std::env::current_exe()?,
            vec![HELPER_ARGUMENT.into()],
        ))
    }

    /// Readers that were stopped and have not ended.
    pub fn stuck(&self) -> usize {
        self.stuck.load(Ordering::Relaxed)
    }

    /// Probes `path` unless the mount table says it is on this machine's own
    /// disks, where the ordinary file checks already answer at once. Reads
    /// the mount table only to decide; blocks no longer than the deadline
    /// and a short grace.
    pub fn probe(&self, path: &Path) -> ProbeResult {
        let storage = Mounts::live().place(path).storage;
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
        self.probe_as(path, storage)
    }

    /// Probes `path` whatever its storage, which is only reported.
    pub fn probe_as(&self, path: &Path, storage: Storage) -> ProbeResult {
        let started = Instant::now();
        let result = |availability, bytes_read, reader_ended, detail: &str| ProbeResult {
            availability,
            storage,
            elapsed: started.elapsed(),
            bytes_read,
            reader_ended,
            detail: detail.into(),
        };
        if self.stuck() >= MAX_STUCK {
            return result(
                Availability::Unavailable,
                0,
                true,
                "Not checked: earlier checks are still stuck on storage that does not answer.",
            );
        }
        let parent = std::process::id();
        let mut command = Command::new(&self.program);
        command
            .args(&self.leading)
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
            // No reader to ask (EmuWiz's own program was replaced while it
            // runs, say). That says nothing about the storage, so Play is
            // not held back for it: the game is tried as it always was.
            return result(
                Availability::Available,
                0,
                true,
                "Not probed: the check could not be started.",
            );
        };
        let finished = loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break true,
                Ok(None) if started.elapsed() >= self.deadline => break false,
                Ok(None) => std::thread::sleep(POLL),
            }
        };
        let elapsed = started.elapsed();
        let reader_ended = finished || self.put_away(&mut child);
        let said = said(&mut child);
        if !reader_ended {
            self.set_aside(child);
        }
        let (availability, bytes_read, detail) = classify(&said, finished, elapsed, self);
        ProbeResult {
            availability,
            storage,
            elapsed,
            bytes_read,
            reader_ended,
            detail: detail.into(),
        }
    }

    /// Stops a reader and waits a short grace for it to end.
    fn put_away(&self, child: &mut Child) -> bool {
        let _ = child.kill();
        // SAFETY: the child's own group (`process_group(0)` when started),
        // and the child is not reaped yet, so the id is still its own.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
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
    fn set_aside(&self, mut child: Child) {
        self.stuck.fetch_add(1, Ordering::Relaxed);
        let stuck = Arc::clone(&self.stuck);
        // Without a thread it stays counted, and is reaped with EmuWiz.
        let _ = std::thread::Builder::new()
            .name("source-probe-reap".into())
            .spawn(move || {
                let _ = child.wait();
                stuck.fetch_sub(1, Ordering::Relaxed);
            });
    }
}

/// What the reader got to say before it ended or was stopped.
#[derive(Debug, Default, PartialEq, Eq)]
struct Said {
    listed: bool,
    folder: bool,
    empty: bool,
    absent: bool,
    read: Option<u64>,
    failed: bool,
}

/// Everything the reader wrote so far, without ever waiting for more.
fn said(child: &mut Child) -> Said {
    let mut said = Said::default();
    let Some(pipe) = child.stdout.take() else {
        return said;
    };
    // SAFETY: a descriptor this function owns.
    if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
        return said;
    }
    let mut bytes = Vec::new();
    let _ = pipe.take(MAX_ANSWER).read_to_end(&mut bytes);
    for line in String::from_utf8_lossy(&bytes).lines() {
        let Some(word) = line.strip_prefix(ANSWER) else {
            continue;
        };
        match word.split_once(' ') {
            Some(("listed", size)) => {
                said.listed = true;
                said.empty = size == "0";
            }
            Some(("read", count)) => {
                said.read = count
                    .parse()
                    .ok()
                    .filter(|count| *count <= PROBE_READ_BYTES as u64);
                said.failed |= said.read.is_none();
            }
            None if word == "folder" => said.folder = true,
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

/// The reader itself: one file. Says what it sees as it goes, so a reader
/// stopped in the middle has still said how far it got.
pub fn run_helper(arguments: &[OsString]) -> Result<(), String> {
    let [path] = arguments else {
        return Err("wrong arguments".into());
    };
    let say = |text: &str| {
        let mut out = io::stdout().lock();
        // On a line of its own, whatever was written before it.
        write!(out, "\n{ANSWER}{text}\n")
            .and_then(|()| out.flush())
            .map_err(|error| error.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Not a test normally; the reader when a test starts it.
    #[test]
    fn helper_entry() {
        if std::env::var_os("EMUWIZ_SOURCE_PROBE_CHILD").is_some() {
            let mut arguments: Vec<OsString> = std::env::args_os().collect();
            run_helper(&arguments.split_off(arguments.len() - 1)).unwrap();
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
        prober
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
        let prober = SourceProber::new(dir.path().join("no such program"), Vec::new());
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
            .probe_as(Path::new("/x"), Storage::Remote);
        assert!(missing.availability.playable());
        assert!(missing.detail.starts_with("Not probed"));
    }

    #[test]
    fn no_more_readers_start_while_too_many_are_stuck() {
        let dir = tempfile::tempdir().unwrap();
        let prober = says(dir.path(), "EMUWIZ-SOURCE-PROBE folder\n", false);
        prober.stuck.store(MAX_STUCK, Ordering::Relaxed);
        let result = prober.probe_as(Path::new("/x"), Storage::Remote);
        assert_eq!(result.availability, Availability::Unavailable);
        assert!(result.detail.starts_with("Not checked"));
        prober.stuck.store(0, Ordering::Relaxed);
        assert_eq!(
            prober
                .probe_as(Path::new("/x"), Storage::Remote)
                .availability,
            Availability::Available
        );
    }

    /// Against a real FUSE mount whose reads stall, fail or deliver nothing,
    /// as an aged-out remote item's do: `scripts/qa/unavailable_source_fixture.py`,
    /// started by hand (CI has no FUSE). Run with
    /// `EMUWIZ_UNAVAILABLE_FIXTURE=<mountpoint>:<control folder>` and
    /// `--ignored`; it switches the fixture's modes and leaves it delivering.
    #[test]
    #[ignore = "needs a mounted scripts/qa/unavailable_source_fixture.py"]
    fn a_real_fuse_mount_that_stops_delivering_is_caught_and_its_reader_reaped() {
        let fixture = std::env::var("EMUWIZ_UNAVAILABLE_FIXTURE")
            .expect("EMUWIZ_UNAVAILABLE_FIXTURE=<mountpoint>:<control folder>");
        let (mountpoint, control) = fixture.split_once(':').unwrap();
        let (mountpoint, control) = (Path::new(mountpoint), Path::new(control));
        let file = fs::read_dir(mountpoint)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.is_file())
            .expect("a file in the fixture");
        let size = fs::metadata(&file).unwrap().len();
        assert!(size > PROBE_READ_BYTES as u64, "use a file over 4 KiB");
        let set = |mode: &str| fs::write(control.join("mode"), mode).unwrap();
        let reads = || fs::read_to_string(control.join("reads.log")).unwrap_or_default();
        let mut prober = real();
        prober.deadline = Duration::from_millis(800);

        // Not taken for this computer's own disks: the probe is asked.
        set("deliver");
        let before = reads().lines().count();
        let delivering = prober.probe(&file);
        assert_ne!(delivering.storage, Storage::Local, "{delivering:?}");
        assert_eq!(delivering.availability, Availability::Available);
        assert_eq!(delivering.bytes_read, PROBE_READ_BYTES as u64);
        // What the storage was asked for: the first 4 KiB, nothing more.
        let asked: u64 = reads()
            .lines()
            .skip(before)
            .map(|line| line.split(' ').nth(2).unwrap().parse::<u64>().unwrap())
            .sum();
        assert!(asked <= PROBE_READ_BYTES as u64, "asked for {asked} bytes");

        set("eio");
        let failing = prober.probe(&file);
        assert_eq!(failing.availability, Availability::Unavailable);
        assert_eq!(failing.detail, "The file is listed, but reading it failed.");

        set("empty");
        let empty = prober.probe(&file);
        assert_eq!(empty.availability, Availability::AgedOut, "{empty:?}");

        // The read is taken by the FUSE server and never answered: the
        // kernel keeps even a killed reader until the server answers.
        set("stall");
        let started = Instant::now();
        let stalled = prober.probe(&file);
        let took = started.elapsed();
        assert_eq!(stalled.availability, Availability::AgedOut, "{stalled:?}");
        assert!(!stalled.availability.playable());
        assert!(took < Duration::from_secs(3), "{took:?}");
        assert!(!stalled.reader_ended, "{stalled:?}");
        assert_eq!(prober.stuck(), 1);
        // Once the storage answers, the set-aside reader is reaped.
        set("deliver");
        let until = Instant::now() + Duration::from_secs(10);
        while prober.stuck() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(prober.stuck(), 0, "the stopped reader was never reaped");
        assert_eq!(
            prober.probe(&file).availability,
            Availability::Available,
            "a retry after the storage recovers is playable"
        );
    }
}
