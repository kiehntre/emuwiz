//! The optional lazy-cache archive helper: `fuse-archive` from
//! fdegros/mount-archive (Apache-2.0). EmuWiz never bundles or installs it;
//! when it is installed, Play mounts a compressed archive through it with
//! `-o lazycache`, so a game member is decoded on demand, each source byte is
//! fetched once, and going back inside the member costs nothing. That lifts
//! the small track limit the Ratarmount route needs (see
//! [`crate::archive_mount_stage`]). Without it nothing changes.
//!
//! The helper runs as a separate process on a private folder made for one
//! launch, exactly as the Ratarmount route does, and is unmounted the same
//! way: only that folder, after the game has ended.

use crate::archive_play_route::{Backends, Budget, MemberCost, PlayRoute, plan_set};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Program names looked for on `PATH`, in order.
pub const HELPER_PROGRAMS: &[&str] = &["fuse-archive", "mount-archive"];
/// An absolute path that names the helper instead of `PATH`.
pub const HELPER_ENV: &str = "EMUWIZ_LAZY_ARCHIVE_HELPER";
/// What the person is told when the helper is not installed.
pub const HOW_TO_GET: &str = "Optional: install fuse-archive (github.com/fdegros/mount-archive, Apache-2.0; a version that offers -o lazycache) to play large compressed disc tracks straight from their archive instead of preparing a copy first. EmuWiz never bundles it.";
/// How long a "found" or "not found" answer is remembered while drawing.
const RECHECK: Duration = Duration::from_secs(5);
/// The most of the helper's program file read to find its options.
const MAX_PROGRAM_BYTES: u64 = 32 * 1024 * 1024;

/// The helper `PATH` (or [`HELPER_ENV`]) offers, if any.
pub fn find_helper() -> Option<PathBuf> {
    type Answer = (Option<PathBuf>, Instant);
    static ANSWER: OnceLock<Mutex<Option<Answer>>> = OnceLock::new();
    let answer = ANSWER.get_or_init(Default::default);
    let mut answer = answer
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((found, at)) = answer.as_ref()
        && at.elapsed() < RECHECK
    {
        return found.clone();
    }
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let found = find_in(
        std::env::var_os(HELPER_ENV).map(PathBuf::from),
        std::env::split_paths(&paths),
    )
    .filter(|program| offers_lazy_cache(program));
    *answer = Some((found.clone(), Instant::now()));
    found
}

/// The helper from an explicit absolute path, else the first program of
/// [`HELPER_PROGRAMS`] in `dirs`. Only an executable regular file counts.
fn find_in(explicit: Option<PathBuf>, dirs: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    if let Some(path) = explicit.filter(|path| path.is_absolute()) {
        return executable(&path).then_some(path);
    }
    let dirs: Vec<PathBuf> = dirs.filter(|dir| dir.is_absolute()).collect();
    HELPER_PROGRAMS.iter().find_map(|name| {
        dirs.iter()
            .map(|dir| dir.join(name))
            .find(|path| executable(path))
    })
}

/// Whether the helper's own usage text, which is built into the program,
/// names `lazycache`: an older fuse-archive without it counts as not
/// installed, so it never stands in for a route that works. Read, never run
/// (this is asked while drawing), and remembered per program file.
fn offers_lazy_cache(program: &Path) -> bool {
    use std::io::Read;
    type Key = (PathBuf, u64, Option<std::time::SystemTime>);
    static SEEN: OnceLock<Mutex<Option<(Key, bool)>>> = OnceLock::new();
    let Ok(meta) = std::fs::metadata(program) else {
        return false;
    };
    let key = (program.to_path_buf(), meta.len(), meta.modified().ok());
    let seen = SEEN.get_or_init(Default::default);
    if let Some((known, answer)) = seen.lock().ok().and_then(|seen| seen.clone())
        && known == key
    {
        return answer;
    }
    let mut bytes = Vec::new();
    let answer = std::fs::File::open(program)
        .and_then(|file| file.take(MAX_PROGRAM_BYTES).read_to_end(&mut bytes))
        .is_ok()
        && bytes
            .windows(b"lazycache".len())
            .any(|window| window == b"lazycache");
    if let Ok(mut seen) = seen.lock() {
        *seen = Some((key, answer));
    }
    answer
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// The play routes this machine can serve: a lazy cache only with the helper.
/// Unit tests never depend on what this machine has on `PATH`: only a helper
/// named by [`HELPER_ENV`] counts there.
pub fn detected_backends() -> Backends {
    let lazy_cache =
        (!cfg!(test) || std::env::var_os(HELPER_ENV).is_some()) && find_helper().is_some();
    Backends {
        stored_window: false,
        lazy_cache,
    }
}

/// Whether members of these sizes, played together, are played straight
/// from a lazy-cache mount under `backends`, within the default budget.
pub fn plays_from_lazy_cache(sizes: &[u64], backends: Backends) -> bool {
    let members: Vec<MemberCost> = sizes
        .iter()
        .map(|&size| MemberCost {
            size,
            packed: size,
            stored: false,
            solid_before: 0,
        })
        .collect();
    plan_set(&members, Budget::default(), backends).route == PlayRoute::LazyCache
}

/// Mounts with the helper, always with `-o lazycache` and read-only. The
/// helper detaches once the mount is up, as Ratarmount does.
#[derive(Debug, Clone)]
pub struct LazyArchiveBackend {
    program: PathBuf,
}

impl LazyArchiveBackend {
    pub fn new(program: PathBuf) -> Self {
        Self { program }
    }

    /// The arguments for one mount: the cache mode is never left to the
    /// helper's default (which decodes the whole archive first).
    pub fn arguments<'a>(archive: &'a Path, mount_path: &'a Path) -> [&'a OsStr; 7] {
        [
            "-q".as_ref(),
            "-o".as_ref(),
            "lazycache".as_ref(),
            "-o".as_ref(),
            "ro".as_ref(),
            archive.as_os_str(),
            mount_path.as_os_str(),
        ]
    }

    pub(crate) fn mount_for_play(&self, archive: &Path, mount_path: &Path) -> crate::Result<()> {
        let program = self.program.to_str().ok_or_else(|| {
            crate::ArchiveFsError::Mount("the archive helper's path is not plain text".into())
        })?;
        crate::run_command_os(program, &Self::arguments(archive, mount_path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn program(dir: &Path, name: &str, mode: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn only_an_executable_helper_is_found_and_the_first_name_wins() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let dirs = || [first.path().to_path_buf(), second.path().to_path_buf()].into_iter();
        assert_eq!(find_in(None, dirs()), None);
        program(first.path(), "fuse-archive", 0o644);
        assert_eq!(find_in(None, dirs()), None, "not executable");
        let other = program(first.path(), "mount-archive", 0o755);
        assert_eq!(find_in(None, dirs()), Some(other));
        let preferred = program(second.path(), "fuse-archive", 0o755);
        assert_eq!(find_in(None, dirs()), Some(preferred));
        // Relative PATH entries are never searched.
        assert_eq!(find_in(None, [PathBuf::from("rel")].into_iter()), None);
    }

    #[test]
    fn an_explicit_helper_must_be_absolute_and_executable() {
        let dir = tempfile::tempdir().unwrap();
        let named = program(dir.path(), "helper", 0o755);
        let fallback = || [dir.path().to_path_buf()].into_iter();
        assert_eq!(find_in(Some(named.clone()), fallback()), Some(named));
        let plain = program(dir.path(), "plain", 0o600);
        assert_eq!(find_in(Some(plain), fallback()), None);
        // A relative name is ignored in favour of the PATH search.
        let found = program(dir.path(), "fuse-archive", 0o755);
        assert_eq!(find_in(Some("helper".into()), fallback()), Some(found));
    }

    #[test]
    fn a_helper_without_lazy_caching_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("new");
        std::fs::write(&new, b"\x7fELF...    -o lazycache   incremental caching...").unwrap();
        assert!(offers_lazy_cache(&new));
        let old = dir.path().join("old");
        std::fs::write(&old, b"\x7fELF...    -o nocache...").unwrap();
        assert!(!offers_lazy_cache(&old));
        assert!(!offers_lazy_cache(&dir.path().join("missing")));
    }

    #[test]
    fn the_cache_mode_is_always_lazy_and_read_only() {
        let args = LazyArchiveBackend::arguments(Path::new("/a/b.zip"), Path::new("/m"));
        let words: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            words,
            ["-q", "-o", "lazycache", "-o", "ro", "/a/b.zip", "/m"]
        );
    }

    #[test]
    fn large_members_play_from_the_lazy_cache_only_with_the_helper() {
        const MIB: u64 = 1024 * 1024;
        let with = Backends {
            stored_window: false,
            lazy_cache: true,
        };
        let without = Backends::default();
        assert!(plays_from_lazy_cache(&[500 * MIB], with));
        assert!(!plays_from_lazy_cache(&[500 * MIB], without));
        // Small enough to read whole once: not a lazy-cache case.
        assert!(!plays_from_lazy_cache(&[8 * MIB], with));
        // Past the cache budget, alone or as a set: prepared, never streamed.
        assert!(!plays_from_lazy_cache(&[4096 * MIB], with));
        assert!(!plays_from_lazy_cache(&[600 * MIB, 600 * MIB], with));
        assert!(plays_from_lazy_cache(&[1024, 400 * MIB, 300 * MIB], with));
    }
}
