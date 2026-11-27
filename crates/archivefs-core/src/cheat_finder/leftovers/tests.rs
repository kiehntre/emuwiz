use super::*;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;

fn parent() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let real = fs::canonicalize(dir.path()).unwrap();
    (dir, real)
}

/// Sets every modification time in the tree (links not followed) an hour back.
fn age(root: &Path) {
    let set = |p: &Path| {
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        let t = libc::timespec {
            tv_sec: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64
                - 3600,
            tv_nsec: 0,
        };
        let times = [t, t];
        // SAFETY: valid path and a two-element timespec array.
        let rc = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        assert_eq!(rc, 0, "{}", p.display());
    };
    let mut pending = vec![root.to_path_buf()];
    let mut all = Vec::new();
    while let Some(d) = pending.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                pending.push(e.path());
            }
            all.push(e.path());
        }
        all.push(d);
    }
    // Deepest first, so a folder's own time is set after its contents.
    all.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for p in all {
        set(&p);
    }
}

/// A session folder whose finder ended without its close step.
fn left_behind(parent: &Path) -> (String, String) {
    let s = ScratchFolder::create(parent).unwrap();
    fs::write(s.scratch().join("retroarch.log"), "log").unwrap();
    let folder = s.folder().to_path_buf();
    drop(s); // no discard: kept, and the lock goes with the descriptor
    age(&folder);
    let token = fs::read_to_string(folder.join(MARKER))
        .unwrap()
        .trim()
        .to_string();
    (
        folder.file_name().unwrap().to_str().unwrap().to_string(),
        token,
    )
}

fn kept_reason<'a>(l: &'a Listing, name: &str) -> &'a str {
    &l.kept.iter().find(|k| k.name == name).unwrap().reason
}

#[test]
fn a_left_behind_folder_is_listed_and_listing_changes_nothing() {
    let (_t, p) = parent();
    let (name, token) = left_behind(&p);
    let l = list_leftovers(&p).unwrap();
    assert_eq!(l.leftovers.len(), 1, "{l:?}");
    assert_eq!(l.leftovers[0].name, name);
    assert_eq!(l.leftovers[0].token, token);
    assert!(l.leftovers[0].age >= LEFTOVER_MIN_AGE);
    assert_eq!(l.leftovers[0].counts.files, 2); // marker + log
    assert!(p.join(&name).join("scratch/retroarch.log").exists());
    // Listing twice gives the same answer (apart from the age, which moves
    // on with the clock): nothing was taken or changed.
    let again = list_leftovers(&p).unwrap();
    let without_age = |l: &Listing| {
        let mut l = l.clone();
        for x in &mut l.leftovers {
            x.age = Duration::ZERO;
        }
        l
    };
    assert_eq!(without_age(&again), without_age(&l));
}

#[test]
fn a_running_session_is_never_offered() {
    let (_t, p) = parent();
    let live = ScratchFolder::create(&p).unwrap();
    age(live.folder());
    let name = live
        .folder()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let l = list_leftovers(&p).unwrap();
    assert!(l.leftovers.is_empty());
    assert!(kept_reason(&l, &name).contains("running Cheat Finder session"));
    let token = fs::read_to_string(live.folder().join(MARKER)).unwrap();
    assert!(remove_leftover(&p, &name, token.trim()).is_err());
    assert!(live.folder().exists());
}

#[test]
fn a_recently_changed_folder_is_kept() {
    let (_t, p) = parent();
    let s = ScratchFolder::create(&p).unwrap();
    let name = s
        .folder()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    drop(s);
    let l = list_leftovers(&p).unwrap();
    assert!(l.leftovers.is_empty());
    assert!(kept_reason(&l, &name).contains("may still be in use"));
}

#[test]
fn a_folder_another_process_works_in_is_kept() {
    let (_t, p) = parent();
    let (name, token) = left_behind(&p);
    let child = Sleeper::start(|c| {
        c.current_dir(p.join(&name).join("scratch"));
    });
    let l = list_leftovers(&p).unwrap();
    let removed = remove_leftover(&p, &name, &token);
    let pid = child.pid();
    drop(child);
    assert!(kept_reason(&l, &name).contains(&format!("process {pid}")));
    assert!(removed.is_err());
    assert!(p.join(&name).exists());
}

#[test]
fn a_process_with_its_home_in_the_folder_and_nothing_open_is_kept() {
    // A RetroArch left running after the finder was killed: HOME in the
    // session folder, working folder elsewhere, no file open there.
    let (_t, p) = parent();
    let (name, _) = left_behind(&p);
    let home = p.join(&name).join("scratch/home");
    let child = Sleeper::start(|c| {
        c.current_dir("/").env("HOME", &home);
    });
    let l = list_leftovers(&p).unwrap();
    let pid = child.pid();
    drop(child);
    assert!(
        kept_reason(&l, &name).contains(&format!("process {pid}")),
        "{l:?}"
    );
}

/// A `sleep 30` child of this test, sent one SIGTERM and reaped on drop
/// (also when an assertion fails first).
struct Sleeper(std::process::Child);

impl Sleeper {
    fn start(set: impl FnOnce(&mut std::process::Command)) -> Self {
        let mut c = std::process::Command::new("sleep");
        c.arg("30");
        set(&mut c);
        Self(c.spawn().unwrap())
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        // SAFETY: kill on the pid of our own child, not yet reaped.
        unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        let _ = self.0.wait();
    }
}

#[test]
fn removal_needs_the_listed_token_and_then_removes_only_that_folder() {
    let (_t, p) = parent();
    let (name, token) = left_behind(&p);
    let (other, _) = left_behind(&p);
    fs::write(p.join("unrelated.txt"), "keep").unwrap();
    let wrong = "0".repeat(32);
    assert!(
        remove_leftover(&p, &name, &wrong)
            .unwrap_err()
            .contains("token")
    );
    assert!(remove_leftover(&p, &name, "short").is_err());
    assert!(p.join(&name).exists());
    match remove_leftover(&p, &name, &token).unwrap() {
        Discard::Removed { files, .. } => assert_eq!(files, 2),
        other => panic!("{other:?}"),
    }
    assert!(!p.join(&name).exists());
    assert!(p.join(&other).exists() && p.join("unrelated.txt").exists());
    let l = list_leftovers(&p).unwrap();
    assert_eq!(l.leftovers.len(), 1);
    assert_eq!(l.leftovers[0].name, other);
}

#[test]
fn links_foreign_folders_and_bad_markers_are_kept() {
    let (_t, p) = parent();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("precious"), "x").unwrap();
    // A link named like a session folder, pointing elsewhere.
    std::os::unix::fs::symlink(outside.path(), p.join("session-00000000000000aa")).unwrap();
    // A folder with no marker.
    fs::create_dir(p.join("session-00000000000000bb")).unwrap();
    // A folder whose marker is a link to a real token file.
    let (linked, token) = left_behind(&p);
    fs::write(outside.path().join("token"), format!("{token}\n")).unwrap();
    fs::remove_file(p.join(&linked).join(MARKER)).unwrap();
    std::os::unix::fs::symlink(outside.path().join("token"), p.join(&linked).join(MARKER)).unwrap();
    // A folder whose marker is not a token.
    let (bad, _) = left_behind(&p);
    fs::write(p.join(&bad).join(MARKER), "not a token\n").unwrap();
    // A name that only starts like one.
    fs::create_dir(p.join("session-xyz")).unwrap();
    age(&p);
    let l = list_leftovers(&p).unwrap();
    assert!(l.leftovers.is_empty(), "{l:?}");
    assert!(kept_reason(&l, "session-00000000000000aa").contains("link"));
    assert!(kept_reason(&l, "session-00000000000000bb").contains("marker"));
    assert!(kept_reason(&l, &linked).contains("marker"));
    assert!(kept_reason(&l, &bad).contains("marker"));
    assert!(kept_reason(&l, "session-xyz").contains("name"));
    assert!(remove_leftover(&p, "session-00000000000000aa", &token).is_err());
    assert!(remove_leftover(&p, &linked, &token).is_err());
    assert!(remove_leftover(&p, "../x", &token).is_err());
    assert!(outside.path().join("precious").exists());
}

#[test]
fn a_missing_parent_lists_nothing_and_a_shared_parent_is_refused() {
    let (_t, p) = parent();
    assert_eq!(list_leftovers(&p.join("none")).unwrap(), Listing::default());
    fs::set_permissions(&p, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(list_leftovers(&p).is_err());
    fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
}
