//! A real FUSE mount of a local synthetic archive, for tests of what is never
//! read on network or archive-mounted storage by itself.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) struct Mount(PathBuf);

impl Drop for Mount {
    fn drop(&mut self) {
        let _ = Command::new("fusermount3")
            .args(["-u", "-z"])
            .arg(&self.0)
            .status();
    }
}

/// Mounts an archive of `files` at `at`. `None` without Ratarmount or FUSE,
/// unless `EMUWIZ_REQUIRE_FUSE_FIXTURE` says they must be there.
pub(crate) fn mount(scratch: &Path, at: &Path, files: &[(&str, &[u8])]) -> Option<Mount> {
    std::fs::create_dir_all(at).unwrap();
    let archive = scratch.join("remote-fixture.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    for (name, body) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap();
    let started = Command::new("ratarmount")
        .arg(&archive)
        .arg(at)
        .env("HOME", scratch)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let mount = Mount(at.to_path_buf());
    let until = Instant::now() + Duration::from_secs(10);
    while !files.iter().all(|(name, _)| at.join(name).exists()) {
        if !started.as_ref().is_ok_and(|s| s.success()) || Instant::now() > until {
            assert!(
                std::env::var_os("EMUWIZ_REQUIRE_FUSE_FIXTURE").is_none(),
                "the Ratarmount fixture could not be mounted: {started:?}"
            );
            eprintln!("skipped: no Ratarmount/FUSE here");
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(archivefs_core::identity_source::hashing::storage_is_weak(
        &at.join(files[0].0)
    ));
    Some(mount)
}

/// Whether this process has read the whole file (recorded for every file on
/// such storage, where the kernel tells mounts apart).
pub(crate) fn was_read(path: &Path) -> bool {
    archivefs_core::identity_source::hashing::session_read(path).is_some()
}
