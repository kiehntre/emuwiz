//! Which exact emulator builds Cheat Finder has been checked on.
//!
//! An emulator updates by itself (Flatpak). Changing values in a running
//! game is only trusted on a build where it was seen to work, so a session
//! asks here first: a build that shipped as tested, or one this machine's
//! own compatibility check has passed, may be used. A pass is remembered
//! for that exact build, so the check is not repeated. Nothing here stops
//! an update, and ordinary play never asks.

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "verified-emulator-builds.json";
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedBuild {
    /// The Cheat Finder profile, e.g. `playstation-2-pcsx2`.
    pub backend: String,
    /// The exact build: a Flatpak deployment's commit.
    pub build: String,
    pub checked_at_unix: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    builds: Vec<VerifiedBuild>,
}

/// The builds remembered under one EmuWiz data folder.
#[derive(Debug, Clone)]
pub struct VerifiedBuilds {
    folder: PathBuf,
}

/// A build id as it may be stored and shown: short plain text.
pub fn plain_build(build: &str) -> bool {
    (1..=128).contains(&build.len())
        && build
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

impl VerifiedBuilds {
    pub fn at(folder: &Path) -> Self {
        Self {
            folder: folder.to_path_buf(),
        }
    }

    fn file(&self) -> PathBuf {
        self.folder.join(FILE_NAME)
    }

    fn load(&self) -> Result<Stored, String> {
        let file = self.file();
        let meta = match std::fs::symlink_metadata(&file) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::default()),
            Err(e) => return Err(format!("{}: {e}", file.display())),
        };
        if !meta.is_file() || meta.len() > MAX_BYTES {
            return Err(format!("{} is not a plain small file", file.display()));
        }
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))
    }

    /// True when `build` shipped as tested (`built_in`) or a check on this
    /// machine passed for exactly it. A record that cannot be read verifies
    /// nothing.
    pub fn is_verified(&self, backend: &str, build: &str, built_in: &[&str]) -> bool {
        built_in.contains(&build)
            || self.load().is_ok_and(|stored| {
                stored
                    .builds
                    .iter()
                    .any(|b| b.backend == backend && b.build == build)
            })
    }

    /// Remembers a passed check for exactly this build.
    pub fn record(&self, backend: &str, build: &str) -> Result<(), String> {
        if !plain_build(build) || !plain_build(backend) {
            return Err("this build has no plain id to remember".into());
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.folder)
            .map_err(|e| format!("{}: {e}", self.folder.display()))?;
        let mut stored = self.load()?;
        if stored
            .builds
            .iter()
            .any(|b| b.backend == backend && b.build == build)
        {
            return Ok(());
        }
        stored.builds.push(VerifiedBuild {
            backend: backend.into(),
            build: build.into(),
            checked_at_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        });
        let text = serde_json::to_string_pretty(&stored).map_err(|e| e.to_string())?;
        // Written whole beside the record, then renamed over it.
        let staged = self
            .folder
            .join(format!(".{FILE_NAME}.{}.new", std::process::id()));
        let result = (|| {
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&staged)?;
            out.write_all(text.as_bytes())?;
            out.sync_all()?;
            std::fs::rename(&staged, self.file())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        result.map_err(|e| format!("{}: {e}", self.file().display()))
    }
}

/// The deployment of a Flatpak application in one installation (`user_dir`:
/// the per-user one, or the system-wide one) that `flatpak run` would start
/// now: the commit its `active` link names.
pub fn installed_flatpak_commit(user_dir: &Path, app_id: &str) -> Result<String, String> {
    let link = user_dir.join("app").join(app_id).join("current/active");
    let not_found = || format!("{app_id} is not installed as a Flatpak application");
    let target = std::fs::read_link(&link).map_err(|_| not_found())?;
    target
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(not_found)
}

/// Where Flatpak keeps system-wide applications (what a plain
/// `flatpak install` uses): Flatpak's own variable, when set.
pub fn flatpak_system_dir() -> PathBuf {
    std::env::var_os("FLATPAK_SYSTEM_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/var/lib/flatpak"))
}

/// The deployment `flatpak run` would start, looking in the per-user
/// installation first and then in the system-wide one, as Flatpak does.
/// The flag: it is the system-wide installation.
pub fn installed_flatpak(
    user_dir: &Path,
    system_dir: &Path,
    app_id: &str,
) -> Result<(String, bool), String> {
    installed_flatpak_commit(user_dir, app_id)
        .map(|commit| (commit, false))
        .or_else(|_| installed_flatpak_commit(system_dir, app_id).map(|commit| (commit, true)))
        .map_err(|_| format!("{app_id} is not installed as a Flatpak application"))
}

/// What a person is told when their emulator's build has not been checked.
pub fn unchecked_message(emulator: &str, build: &str, how_to_check: &str) -> String {
    let short: String = build.chars().take(12).collect();
    format!(
        "Cheat Finder has not been checked with this version of {emulator} yet (build {short}). \
         {emulator} was probably updated. Playing the game normally is not affected. To check \
         this version now, in a session of its own that touches none of your saves, \
         {how_to_check}. A pass is remembered for this version."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passed_check_is_remembered_for_exactly_that_build() {
        let tmp = tempfile::tempdir().unwrap();
        let builds = VerifiedBuilds::at(&tmp.path().join("data"));
        let (shipped, updated) = ("a".repeat(64), "b".repeat(64));
        assert!(builds.is_verified("ps2", &shipped, &[&shipped]));
        assert!(!builds.is_verified("ps2", &updated, &[&shipped]));
        builds.record("ps2", &updated).unwrap();
        builds.record("ps2", &updated).unwrap();
        assert!(builds.is_verified("ps2", &updated, &[&shipped]));
        // Another backend, or another build, is not verified by it.
        assert!(!builds.is_verified("xbox", &updated, &[]));
        assert!(!builds.is_verified("ps2", &"c".repeat(64), &[]));
        let text = std::fs::read_to_string(tmp.path().join("data").join(FILE_NAME)).unwrap();
        assert_eq!(text.matches(&updated).count(), 1);
    }

    #[test]
    fn a_record_that_cannot_be_read_verifies_nothing_and_is_not_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(FILE_NAME), "not json").unwrap();
        let builds = VerifiedBuilds::at(tmp.path());
        assert!(!builds.is_verified("ps2", &"b".repeat(64), &[]));
        assert!(builds.record("ps2", &"b".repeat(64)).is_err());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(FILE_NAME)).unwrap(),
            "not json"
        );
        assert!(builds.record("ps2", "../x").is_err());
    }

    #[test]
    fn the_installed_build_is_the_one_flatpak_would_start() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app/net.pcsx2.PCSX2/current");
        std::fs::create_dir_all(&app).unwrap();
        let commit = "d".repeat(64);
        std::os::unix::fs::symlink(&commit, app.join("active")).unwrap();
        // A system-wide installation is found when there is no per-user one.
        let nowhere = tmp.path().join("none");
        assert_eq!(
            installed_flatpak(&nowhere, tmp.path(), "net.pcsx2.PCSX2"),
            Ok((commit.clone(), true))
        );
        assert_eq!(
            installed_flatpak(tmp.path(), &nowhere, "net.pcsx2.PCSX2"),
            Ok((commit.clone(), false))
        );
        assert!(installed_flatpak(&nowhere, &nowhere, "net.pcsx2.PCSX2").is_err());
        assert_eq!(
            installed_flatpak_commit(tmp.path(), "net.pcsx2.PCSX2").unwrap(),
            commit
        );
        assert!(installed_flatpak_commit(tmp.path(), "org.other.App").is_err());
        let message = unchecked_message("PCSX2", &commit, "run: emuwiz-cli cheat-finder check");
        assert!(message.contains("dddddddddddd)") && message.contains("not affected"));
    }
}
