//! Runs a disc check in a process of its own. A read of storage that stopped
//! answering cannot be interrupted from inside a program, so the reader is a
//! child that can be stopped, with a time limit and a way to cancel it.
//!
//! The kernel does not let even a killed process go while a FUSE server sits
//! on its request. Such a child is set aside for a thread of its own to reap
//! as soon as it does end; the check itself ends all the same.

use super::associate::{DiscCheck, check_disc, not_checkable};
use super::storage::{MountWatch, Storage};
use crate::memory_card_manager::CardPlatform;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// First argument that makes an EmuWiz executable the reader.
pub const HELPER_ARGUMENT: &str = "--emuwiz-internal-disc-check-v1";
const ANSWER: &str = "EMUWIZ-DISC-CHECK ";
const TIME_LIMIT: Duration = Duration::from_secs(60);
/// How long a stopped reader is waited for before it is set aside.
const GRACE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(20);
const MAX_ANSWER: u64 = 16 * 1024;
/// With this many readers that cannot be ended, no more are started on
/// storage that is not local. Local checks are never refused for it.
const MAX_STUCK: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckFailure {
    /// No disc code could be read; says why.
    Unreadable(String),
    /// `ended`: whether the reader itself is gone.
    TimedOut {
        after: Duration,
        ended: bool,
    },
    Cancelled {
        ended: bool,
    },
    /// Too many earlier readers are stuck on storage that does not answer.
    TooManyStuck,
}

impl CheckFailure {
    pub fn explanation(&self) -> String {
        let left = |ended: &bool| {
            if *ended {
                ""
            } else {
                " Its reader ends by itself when that storage answers or is disconnected."
            }
        };
        match self {
            Self::Unreadable(why) => format!("the disc code could not be read: {why}."),
            Self::TimedOut { after, ended } => format!(
                "the storage did not answer within {} seconds, so the check was stopped. Nothing was confirmed.{}",
                after.as_secs(),
                left(ended)
            ),
            Self::Cancelled { ended } => format!(
                "the check was cancelled. Nothing was confirmed.{}",
                left(ended)
            ),
            Self::TooManyStuck => "not started, because earlier checks are still stuck on storage that does not answer. Reconnect that storage, or restart EmuWiz.".into(),
        }
    }
}

/// How readers are started and stopped. Production runs this executable
/// again; tests run stand-ins.
#[derive(Clone)]
pub struct DiscChecker {
    pub program: PathBuf,
    /// Arguments before the platform, the storage and the file.
    pub leading: Vec<OsString>,
    pub environment: Vec<(OsString, OsString)>,
    pub time_limit: Duration,
    grace: Duration,
    stop: fn(&mut Child),
    stuck: Arc<AtomicUsize>,
}

impl DiscChecker {
    pub fn new(program: PathBuf, leading: Vec<OsString>) -> Self {
        Self {
            program,
            leading,
            environment: Vec::new(),
            time_limit: TIME_LIMIT,
            grace: GRACE,
            stop,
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

    /// Checks one file, until it answers, the time limit passes or `cancel`
    /// is set. Blocks for no longer than the limit and a short grace.
    pub fn check(
        &self,
        platform: CardPlatform,
        path: &Path,
        shown: Storage,
        cancel: &AtomicBool,
    ) -> Result<DiscCheck, CheckFailure> {
        if let Some(why) = not_checkable(path) {
            return Err(CheckFailure::Unreadable(why.into()));
        }
        if self.stuck() >= MAX_STUCK && shown != Storage::Local {
            return Err(CheckFailure::TooManyStuck);
        }
        let unreadable = |error: io::Error| {
            CheckFailure::Unreadable(format!("the reader could not be used ({error})"))
        };
        // Before the file is looked at: whatever is mounted or unmounted from
        // now on leaves its result without meaning.
        let watch = MountWatch::start();
        let parent = std::process::id();
        let mut command = Command::new(&self.program);
        command
            .args(&self.leading)
            .arg(platform.label())
            .arg(storage_word(shown))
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
        let mut child = command.spawn().map_err(unreadable)?;
        let started = Instant::now();
        let failure = loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    return answer(&mut child, path).map(|mut check| {
                        check.watch = watch;
                        check
                    });
                }
                Ok(None) if cancel.load(Ordering::Relaxed) => {
                    break CheckFailure::Cancelled { ended: false };
                }
                Ok(None) if started.elapsed() >= self.time_limit => {
                    break CheckFailure::TimedOut {
                        after: self.time_limit,
                        ended: false,
                    };
                }
                Ok(None) => std::thread::sleep(POLL),
                // Not this program's child any more, so nothing to stop.
                Err(error) => return Err(unreadable(error)),
            }
        };
        let gone = self.put_away(child);
        Err(match failure {
            CheckFailure::Cancelled { .. } => CheckFailure::Cancelled { ended: gone },
            CheckFailure::TimedOut { after, .. } => CheckFailure::TimedOut { after, ended: gone },
            other => other,
        })
    }

    /// Stops a reader; leaves it to be reaped if it does not end in time.
    fn put_away(&self, mut child: Child) -> bool {
        // Ended, or not this program's child any more: nothing to stop.
        match child.try_wait() {
            Ok(None) => (self.stop)(&mut child),
            _ => return true,
        }
        let until = Instant::now() + self.grace;
        loop {
            match child.try_wait() {
                Ok(None) if Instant::now() < until => std::thread::sleep(POLL),
                Ok(None) => break,
                _ => return true,
            }
        }
        // Its pipe is of no use any more.
        drop(child.stdout.take());
        self.stuck.fetch_add(1, Ordering::Relaxed);
        let stuck = Arc::clone(&self.stuck);
        // Without a thread it stays counted, and is reaped with EmuWiz.
        let _ = std::thread::Builder::new().spawn(move || {
            let _ = child.wait();
            stuck.fetch_sub(1, Ordering::Relaxed);
        });
        false
    }
}

/// Only for a child not reaped yet, so its ids are still its own.
fn stop(child: &mut Child) {
    let _ = child.kill();
    // SAFETY: the child's own group (`process_group(0)` when started).
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
}

fn answer(child: &mut Child, path: &Path) -> Result<DiscCheck, CheckFailure> {
    let none = || CheckFailure::Unreadable("the reader stopped without an answer".into());
    let pipe = child.stdout.take().ok_or_else(none)?;
    // The child is gone, so all it wrote is there; never wait for more.
    // SAFETY: a descriptor this function owns.
    if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
        return Err(none());
    }
    let mut bytes = Vec::new();
    let _ = pipe.take(MAX_ANSWER).read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix(ANSWER))
        .ok_or_else(none)?;
    let mut check = serde_json::from_str::<Result<DiscCheck, String>>(line)
        .map_err(|_| none())?
        .map_err(CheckFailure::Unreadable)?;
    check.path = path.to_path_buf();
    Ok(check)
}

fn storage_word(storage: Storage) -> &'static str {
    match storage {
        Storage::Local => "local",
        Storage::Unknown => "unknown",
        Storage::Remote => "remote",
    }
}

/// The reader itself: the platform, the storage shown and the file.
pub fn run_helper(arguments: &[OsString]) -> Result<(), String> {
    let [platform, storage, path] = arguments else {
        return Err("wrong arguments".into());
    };
    let platform = [CardPlatform::PlayStation, CardPlatform::PlayStation2]
        .into_iter()
        .find(|known| platform == known.label())
        .ok_or("unknown platform")?;
    let shown = [Storage::Local, Storage::Unknown, Storage::Remote]
        .into_iter()
        .find(|known| storage == storage_word(*known))
        .ok_or("unknown storage")?;
    let result = check_disc(platform, Path::new(path), shown);
    let text = serde_json::to_string(&result).map_err(|error| error.to_string())?;
    let mut out = io::stdout().lock();
    write!(out, "\n{ANSWER}{text}\n")
        .and_then(|()| out.flush())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const PS1: CardPlatform = CardPlatform::PlayStation;

    /// Not a test normally; the reader when a test starts it.
    #[test]
    fn helper_entry() {
        if std::env::var_os("EMUWIZ_DISC_CHECK_CHILD").is_some() {
            let mut arguments: Vec<OsString> = std::env::args_os().collect();
            run_helper(&arguments.split_off(arguments.len() - 3)).unwrap();
        }
    }

    fn real() -> DiscChecker {
        let mut checker = DiscChecker::new(
            std::env::current_exe().unwrap(),
            [
                "--exact",
                "save_library::disc_check::tests::helper_entry",
                "--nocapture",
                "--test-threads=1",
            ]
            .map(OsString::from)
            .to_vec(),
        );
        checker
            .environment
            .push(("EMUWIZ_DISC_CHECK_CHILD".into(), "1".into()));
        checker
    }

    /// A reader blocked in the kernel, opening a pipe nobody writes to. Puts
    /// its process id beside the pipe first.
    fn hung(dir: &Path) -> DiscChecker {
        let pipe = dir.join("pipe");
        if !pipe.exists() {
            let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
            assert!(made.success());
        }
        let mut checker = DiscChecker::new(
            "/bin/sh".into(),
            [
                OsString::from("-c"),
                "echo $$ >> \"$0\"; exec 3< \"$1\"".into(),
                dir.join("pids").into(),
                pipe.into(),
            ]
            .to_vec(),
        );
        checker.time_limit = Duration::from_millis(400);
        checker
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
    fn the_readers_own_answer_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.chd");
        fs::write(&file, b"x").unwrap();
        let go = AtomicBool::new(false);
        let checker = real();
        let error = checker
            .check(PS1, &file, Storage::Local, &go)
            .unwrap_err()
            .explanation();
        assert!(error.contains("disc code"), "{error}");
        let error = checker
            .check(PS1, &file, Storage::Remote, &go)
            .unwrap_err()
            .explanation();
        assert!(error.contains("look again"), "{error}");

        // An answer is read whole, and for the file that was asked about.
        let json = r#"{"Ok":{"code":"SLUS-00404","place":{"storage":"Local","mount_id":null,"absent":false},"size":1,"modified_unix":2,"inode":3,"device":4}}"#;
        let says = |line: String| {
            DiscChecker::new(
                "/bin/sh".into(),
                vec!["-c".into(), "printf '%s\\n' \"$0\"".into(), line.into()],
            )
        };
        let found = says(format!("{ANSWER}{json}"))
            .check(PS1, &file, Storage::Local, &go)
            .unwrap();
        assert_eq!((found.code.as_str(), &found.path), ("SLUS-00404", &file));
        for wrong in [String::new(), format!("{ANSWER}{{"), json.to_string()] {
            assert_eq!(
                says(wrong).check(PS1, &file, Storage::Local, &go),
                Err(CheckFailure::Unreadable(
                    "the reader stopped without an answer".into()
                ))
            );
        }
        let missing = DiscChecker::new(dir.path().join("no such program"), Vec::new());
        assert!(matches!(
            missing.check(PS1, &file, Storage::Local, &go),
            Err(CheckFailure::Unreadable(_))
        ));
    }

    #[test]
    fn a_hung_read_times_out_and_its_reader_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let checker = hung(dir.path());
        let started = Instant::now();
        let result = checker.check(
            PS1,
            Path::new("/x"),
            Storage::Remote,
            &AtomicBool::new(false),
        );
        assert_eq!(
            result,
            Err(CheckFailure::TimedOut {
                after: checker.time_limit,
                ended: true
            })
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(running(dir.path()).is_empty());
        assert_eq!(checker.stuck(), 0);
    }

    #[test]
    fn cancelling_stops_several_hung_readers_and_a_local_check_runs_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let mut checker = hung(dir.path());
        checker.time_limit = Duration::from_secs(120);
        let cancel = Arc::new(AtomicBool::new(false));
        let jobs: Vec<_> = (0..3)
            .map(|_| {
                let (checker, cancel) = (checker.clone(), Arc::clone(&cancel));
                std::thread::spawn(move || {
                    checker.check(PS1, Path::new("/x"), Storage::Remote, &cancel)
                })
            })
            .collect();
        let until = Instant::now() + Duration::from_secs(20);
        while running(dir.path()).len() < 3 {
            assert!(Instant::now() < until, "the readers did not start");
            std::thread::sleep(POLL);
        }
        let file = dir.path().join("a.chd");
        fs::write(&file, b"x").unwrap();
        assert!(matches!(
            real().check(PS1, &file, Storage::Local, &AtomicBool::new(false)),
            Err(CheckFailure::Unreadable(_))
        ));
        assert!(jobs.iter().all(|job| !job.is_finished()));
        cancel.store(true, Ordering::Relaxed);
        for job in jobs {
            assert_eq!(
                job.join().unwrap(),
                Err(CheckFailure::Cancelled { ended: true })
            );
        }
        assert!(running(dir.path()).is_empty());
    }

    /// On a real mount whose server holds every read until the release file
    /// is made: the kernel then keeps even a killed reader.
    #[test]
    #[ignore = "needs a FUSE mount that hangs"]
    fn a_real_hung_mount() {
        let path = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let (Some(file), Some(release)) = (path("EMUWIZ_HUNG_FILE"), path("EMUWIZ_HUNG_RELEASE"))
        else {
            return;
        };
        let mut checker = real();
        checker.time_limit = Duration::from_secs(2);
        let go = AtomicBool::new(false);
        let mounts = super::super::storage::Mounts::live();
        assert_eq!(mounts.place(&file).storage, Storage::Remote);
        let started = Instant::now();
        let error = checker.check(PS1, &file, Storage::Remote, &go).unwrap_err();
        println!("timed out: {error:?} in {:?}", started.elapsed());
        assert!(matches!(error, CheckFailure::TimedOut { .. }));
        assert!(started.elapsed() < Duration::from_secs(8));
        let cancel = Arc::new(AtomicBool::new(false));
        let job = {
            let (checker, cancel, file) = (checker.clone(), Arc::clone(&cancel), file.clone());
            std::thread::spawn(move || checker.check(PS1, &file, Storage::Remote, &cancel))
        };
        std::thread::sleep(Duration::from_millis(500));
        let local = file.parent().unwrap().with_file_name("local.chd");
        fs::write(&local, b"x").unwrap();
        let answer = checker.check(PS1, &local, Storage::Local, &go);
        println!(
            "local meanwhile: {answer:?}, remote still running: {}",
            !job.is_finished()
        );
        assert!(matches!(answer, Err(CheckFailure::Unreadable(_))));
        cancel.store(true, Ordering::Relaxed);
        println!("cancelled: {:?}", job.join().unwrap().unwrap_err());
        println!("stuck readers: {}", checker.stuck());
        fs::write(&release, b"").unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        while checker.stuck() > 0 {
            assert!(Instant::now() < until, "the readers were not reaped");
            std::thread::sleep(POLL);
        }
        println!("after the storage answered: stuck readers 0");
    }

    #[test]
    fn nothing_is_signalled_once_waiting_for_the_reader_fails() {
        static STOPPED: AtomicBool = AtomicBool::new(false);
        let mut checker = real();
        checker.stop = |_| STOPPED.store(true, Ordering::Relaxed);
        let child = Command::new("/bin/true").spawn().unwrap();
        // Reaped behind its back, so its id may be anyone's.
        let mut status = 0;
        // SAFETY: waits for this test's own child.
        let reaped = unsafe { libc::waitpid(child.id() as i32, &mut status, 0) };
        assert_eq!(reaped, child.id() as i32);
        assert!(checker.put_away(child));
        assert!(!STOPPED.load(Ordering::Relaxed));
    }

    #[test]
    fn a_reader_that_will_not_end_is_set_aside_and_reaped_later() {
        let dir = tempfile::tempdir().unwrap();
        let mut checker = hung(dir.path());
        // Stands in for a process the kernel will not let go.
        checker.stop = |_| {};
        checker.grace = Duration::from_millis(50);
        let go = AtomicBool::new(false);
        for _ in 0..MAX_STUCK {
            let error = checker
                .check(PS1, Path::new("/x"), Storage::Remote, &go)
                .unwrap_err();
            assert!(matches!(error, CheckFailure::TimedOut { ended: false, .. }));
            assert!(error.explanation().contains("ends by itself"));
        }
        assert_eq!(checker.stuck(), MAX_STUCK);
        for storage in [Storage::Remote, Storage::Unknown] {
            assert_eq!(
                checker.check(PS1, Path::new("/x"), storage, &go),
                Err(CheckFailure::TooManyStuck)
            );
        }
        // Local checks are not refused.
        let mut local = real();
        local.stuck = Arc::clone(&checker.stuck);
        let file = dir.path().join("a.chd");
        fs::write(&file, b"x").unwrap();
        assert!(matches!(
            local.check(PS1, &file, Storage::Local, &go),
            Err(CheckFailure::Unreadable(_))
        ));
        // The storage answers: the readers end and are reaped.
        let pipe = fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("pipe"))
            .unwrap();
        // Nothing is asked of the checker meanwhile: not even a dead process
        // is left.
        let until = Instant::now() + Duration::from_secs(20);
        while !running(dir.path()).is_empty() {
            assert!(Instant::now() < until, "the readers were not reaped");
            std::thread::sleep(POLL);
        }
        drop(pipe);
        while checker.stuck() > 0 {
            assert!(Instant::now() < until, "the readers are still counted");
            std::thread::sleep(POLL);
        }
    }
}
