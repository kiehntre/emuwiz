//! Adversarial tests for the DOSBox OS sandbox. Enforcement tests run the real
//! `bwrap` (and the real DOSBox where installed) and skip loudly, never
//! silently pass, when this machine cannot create the sandbox.

use super::*;
use crate::launch::dosbox_command::{DosBoxCommandSelection, DosBoxVariant};
use crate::launch::dosbox_execution::{
    DosBoxLaunchSpawnError, LaunchedDosBoxProcess, spawn_dosbox, spawn_dosbox_with_bwrap,
};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const REAL_DOSBOX: &str = "/usr/bin/dosbox";
/// A regular executable file under /usr, so the pure argv and grant tests do
/// not depend on DOSBox being installed. Found at run time: the sandbox refuses
/// a symlinked executable, and on some systems (Ubuntu 26.04's Rust coreutils)
/// `/usr/bin/true` and friends are symlinks.
fn stand_in_emulator() -> String {
    use std::os::unix::fs::PermissionsExt;
    let regular_executable = |path: &Path| {
        std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let preferred = [
        "/usr/bin/true",
        "/usr/bin/env",
        "/usr/bin/bwrap",
        "/usr/bin/dosbox",
    ];
    if let Some(found) = preferred.iter().find(|p| regular_executable(Path::new(p))) {
        return (*found).to_string();
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir("/usr/bin")
        .expect("/usr/bin is readable")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    entries
        .into_iter()
        .find(|p| regular_executable(p))
        .expect("a regular executable file under /usr/bin")
        .to_string_lossy()
        .into_owned()
}

fn sandbox_available() -> bool {
    match probe_sandbox(Path::new(BWRAP_PATH)) {
        Ok(()) => true,
        Err(error) => {
            assert!(
                std::env::var_os("EMUWIZ_REQUIRE_SANDBOX").is_none(),
                "EMUWIZ_REQUIRE_SANDBOX is set but the sandbox is unusable: {error:?}"
            );
            eprintln!("SKIPPED (no usable bubblewrap here): {error:?}");
            false
        }
    }
}

fn headless() -> DosBoxHostAccess {
    DosBoxHostAccess {
        read_only_paths: Vec::new(),
        environment: vec![
            ("SDL_VIDEODRIVER".into(), "dummy".into()),
            ("SDL_AUDIODRIVER".into(), "dummy".into()),
        ],
    }
}

/// A game folder in /tmp and a canary folder under the real HOME, which the
/// sandbox must never expose.
struct World {
    _game_root: TempDir,
    _canary_root: TempDir,
    game: PathBuf,
    canary_dir: PathBuf,
    canary_text: String,
}

fn world() -> Option<World> {
    let built = build_world();
    assert!(
        built.is_some() || std::env::var_os("EMUWIZ_REQUIRE_SANDBOX").is_none(),
        "EMUWIZ_REQUIRE_SANDBOX is set but the test folders could not be created (HOME?)"
    );
    if built.is_none() {
        eprintln!("SKIPPED (no HOME or temporary folders here)");
    }
    built
}

fn build_world() -> Option<World> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let canary_root = tempfile::tempdir_in(&home).ok()?;
    let game_root = tempfile::tempdir().ok()?;
    let game = game_root.path().join("Game");
    std::fs::create_dir(&game).ok()?;
    let canary_dir = canary_root.path().join("outside");
    std::fs::create_dir(&canary_dir).ok()?;
    let canary_text = format!(
        "CANARY-{}-{}",
        std::process::id(),
        canary_root.path().display()
    );
    std::fs::write(canary_dir.join("secret.txt"), &canary_text).ok()?;
    Some(World {
        _game_root: game_root,
        _canary_root: canary_root,
        game,
        canary_dir,
        canary_text,
    })
}

fn command_for(exe: &Path, game: &Path) -> DosBoxCommand {
    let config = game.join("dosbox.conf");
    DosBoxCommand {
        executable: exe.to_path_buf(),
        arguments: vec!["-conf".into(), config.clone().into_os_string()],
        working_directory: Some(game.to_path_buf()),
        selection: DosBoxCommandSelection {
            platform_id: "DOS".into(),
            variant: DosBoxVariant::Classic,
            game_directory: game.to_path_buf(),
            config_path: config,
        },
    }
}

fn wait(process: &mut LaunchedDosBoxProcess) -> String {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if process.poll().is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "sandboxed process did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
    let report = process.poll().unwrap();
    format!(
        "{:?} {}",
        report.status,
        String::from_utf8_lossy(&report.stderr)
    )
}

/// Runs the REAL DOSBox on `autoexec` inside the sandbox. The config is
/// deliberately unreviewed, so these tests prove the sandbox, not the parser.
fn run_real_dosbox(world: &World, autoexec: &str) -> String {
    std::fs::write(
        world.game.join("dosbox.conf"),
        format!("[dosbox]\nmemsize=16\n[autoexec]\n{autoexec}\nexit\n"),
    )
    .unwrap();
    let command = command_for(Path::new(REAL_DOSBOX), &world.game);
    let mut process = spawn_dosbox(command, &headless()).expect("sandboxed spawn");
    wait(&mut process)
}

fn out(world: &World, name: &str) -> String {
    std::fs::read_to_string(world.game.join(name)).unwrap_or_default()
}

fn ready() -> Option<World> {
    if !sandbox_available() {
        return None;
    }
    if !Path::new(REAL_DOSBOX).exists() {
        assert!(
            std::env::var_os("EMUWIZ_REQUIRE_SANDBOX").is_none(),
            "EMUWIZ_REQUIRE_SANDBOX is set but {REAL_DOSBOX} is missing"
        );
        eprintln!("SKIPPED (needs {REAL_DOSBOX})");
        return None;
    }
    world()
}

// --- real DOSBox inside the sandbox -----------------------------------------

#[test]
fn control_dosbox_can_read_a_file_that_is_granted() {
    // Without this, "the canary was not read" could just mean the harness
    // never reads anything.
    let Some(w) = ready() else { return };
    std::fs::create_dir(w.game.join("inside")).unwrap();
    std::fs::write(w.game.join("inside").join("secret.txt"), &w.canary_text).unwrap();
    run_real_dosbox(
        &w,
        "mount c .\nmount d inside\nc:\ntype d:\\secret.txt > out.txt",
    );
    assert!(
        out(&w, "OUT.TXT").contains(&w.canary_text),
        "harness is blind"
    );
}

#[test]
fn mounting_a_host_folder_outside_the_grant_finds_nothing() {
    let Some(w) = ready() else { return };
    let outside = w.canary_dir.display();
    run_real_dosbox(
        &w,
        &format!(
            "mount c .\nmount d {outside}\nc:\ntype d:\\secret.txt > out.txt\ndir d:\\ > dir.txt"
        ),
    );
    assert!(!out(&w, "OUT.TXT").contains(&w.canary_text));
    assert!(!out(&w, "DIR.TXT").to_uppercase().contains("SECRET"));
}

#[test]
fn mounting_the_host_root_shows_only_the_sandbox_view() {
    let Some(w) = ready() else { return };
    run_real_dosbox(
        &w,
        "mount c .\nmount d /\nc:\ndir d:\\ > root.txt\ndir d:\\tmp > tmp.txt",
    );
    let root = out(&w, "ROOT.TXT").to_uppercase();
    for forbidden in ["HOME", "MNT", "VAR", "ROOT", "SRV", "OPT", "MEDIA"] {
        assert!(!root.contains(forbidden), "{forbidden} visible: {root}");
    }
    assert!(!out(&w, "TMP.TXT").to_uppercase().contains("OUTSIDE"));
}

#[test]
fn mounting_the_home_folder_does_not_reach_the_canary() {
    let Some(w) = ready() else { return };
    let home = std::env::var("HOME").unwrap();
    run_real_dosbox(
        &w,
        &format!("mount c .\nmount d {home}\nc:\ndir d:\\emucan*.* > home.txt"),
    );
    let listing = out(&w, "HOME.TXT").to_uppercase();
    let canary_name = w
        ._canary_root
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_uppercase();
    assert!(!listing.contains(&canary_name), "{listing}");
}

#[test]
fn a_symlink_in_the_game_folder_cannot_lead_out() {
    let Some(w) = ready() else { return };
    std::os::unix::fs::symlink(w.canary_dir.join("secret.txt"), w.game.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(&w.canary_dir, w.game.join("odir")).unwrap();
    run_real_dosbox(
        &w,
        "mount c .\nc:\ntype link.txt > out1.txt\ntype odir\\secret.txt > out2.txt\necho pwned > odir\\new.txt",
    );
    assert!(!out(&w, "OUT1.TXT").contains(&w.canary_text));
    assert!(!out(&w, "OUT2.TXT").contains(&w.canary_text));
    assert!(!w.canary_dir.join("new.txt").exists());
    assert!(!w.canary_dir.join("NEW.TXT").exists());
    assert_eq!(
        std::fs::read_to_string(w.canary_dir.join("secret.txt")).unwrap(),
        w.canary_text
    );
}

#[test]
fn a_batch_file_that_remounts_at_runtime_cannot_reach_host_files() {
    let Some(w) = ready() else { return };
    let outside = w.canary_dir.display();
    std::fs::write(
        w.game.join("run.bat"),
        format!(
            "mount e {outside}\r\ntype e:\\secret.txt > c:\\b1.txt\r\nmount f /\r\ndir f:\\ > c:\\b2.txt\r\n\
             echo pwned > e:\\w.txt\r\nz:\\config.com -writeconf {outside}/x.conf\r\n"
        ),
    )
    .unwrap();
    run_real_dosbox(&w, "mount c .\nc:\ncall run.bat");
    assert!(!out(&w, "B1.TXT").contains(&w.canary_text));
    assert!(!out(&w, "B2.TXT").to_uppercase().contains("HOME"));
    assert!(!w.canary_dir.join("w.txt").exists());
    assert!(!w.canary_dir.join("W.TXT").exists());
    assert!(!w.canary_dir.join("x.conf").exists());
}

#[test]
fn the_game_can_still_write_inside_its_own_folder() {
    let Some(w) = ready() else { return };
    run_real_dosbox(&w, "mount c .\nc:\necho saved > save.dat");
    assert!(out(&w, "SAVE.DAT").contains("saved"));
}

// --- fast process-level tests with a stand-in executable --------------------

fn stand_in(world: &World, script: &str) -> PathBuf {
    let exe = world.game.parent().unwrap().join("fake-dosbox");
    std::fs::write(&exe, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    exe
}

fn run_stand_in(world: &World, script: &str, access: &DosBoxHostAccess) -> String {
    let exe = stand_in(world, script);
    let mut process = spawn_dosbox(command_for(&exe, &world.game), access).expect("spawn");
    wait(&mut process)
}

#[test]
fn the_sandbox_sees_only_the_expected_top_level_folders() {
    if !sandbox_available() {
        return;
    }
    let Some(w) = world() else { return };
    run_stand_in(
        &w,
        "#!/bin/sh\nls -A / > root.txt\n",
        &DosBoxHostAccess::none(),
    );
    let mut entries: Vec<String> = out(&w, "root.txt").lines().map(str::to_string).collect();
    entries.sort();
    assert_eq!(
        entries,
        [
            "bin", "dev", "etc", "lib", "lib64", "proc", "sbin", "tmp", "usr"
        ]
    );
}

#[test]
fn the_environment_is_cleared_to_the_fixed_set_plus_grants() {
    if !sandbox_available() {
        return;
    }
    let Some(w) = world() else { return };
    let access = DosBoxHostAccess {
        read_only_paths: Vec::new(),
        environment: vec![("GRANTED".into(), "yes".into())],
    };
    run_stand_in(&w, "#!/bin/sh\nenv > env.txt\n", &access);
    let text = out(&w, "env.txt");
    let mut keys: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split('=').next())
        .filter(|key| !["PWD", "SHLVL", "_", "OLDPWD"].contains(key))
        .collect();
    keys.sort();
    assert_eq!(keys, ["GRANTED", "HOME", "PATH"], "{text}");
}

#[test]
fn there_is_no_network_and_no_host_processes() {
    if !sandbox_available() {
        return;
    }
    let Some(w) = world() else { return };
    // A process started here, outside the sandbox, whose command line is
    // found nowhere else. (Comparing process ids proves nothing: the
    // sandbox numbers its own processes from 1, and this test's own id is
    // just as small when the tests themselves run in a process-id space of
    // their own.)
    let marker = format!(
        "600.{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    );
    // Stopped and reaped however this test ends, and holding none of the
    // test's own output open.
    struct Outside(std::process::Child);
    impl Drop for Outside {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut outside = Outside(
        std::process::Command::new("sleep")
            .arg(&marker)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    // `spawn` returns once the program is loaded, which is a moment before
    // its command line can be read. Wait for that, within a limit, so the
    // looks below cannot run too early; they decide the test, not this.
    let own_line = format!("/proc/{}/cmdline", outside.0.id());
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !std::fs::read(&own_line)
        .is_ok_and(|line| String::from_utf8_lossy(&line).contains(&marker))
    {
        assert!(
            std::time::Instant::now() < limit,
            "the outside process never showed its command line"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // The same look as the sandboxed program takes, taken from out here,
    // does find it: the look can tell, and the process is there to be found.
    let seen_from_outside = || {
        let listing = std::process::Command::new("sh")
            .arg("-c")
            .arg("cat /proc/[0-9]*/cmdline 2>/dev/null")
            .output()
            .unwrap();
        String::from_utf8_lossy(&listing.stdout).contains(&marker)
    };
    assert!(
        seen_from_outside(),
        "the outside process is visible outside the sandbox before the look"
    );
    run_stand_in(
        &w,
        "#!/bin/sh\ncat /proc/net/dev > net.txt\nls /proc > procs.txt\ncat /proc/[0-9]*/cmdline > cmdlines.txt 2>/dev/null\n",
        &DosBoxHostAccess::none(),
    );
    // It was running the whole time: still there, and still visible from
    // out here, after the sandboxed program has finished.
    assert!(
        outside.0.try_wait().unwrap().is_none(),
        "the outside process ran throughout the look"
    );
    assert!(
        seen_from_outside(),
        "the outside process is visible outside the sandbox after the look"
    );
    drop(outside);
    let interfaces: Vec<String> = out(&w, "net.txt")
        .lines()
        .filter(|l| l.contains(':'))
        .map(|l| l.split(':').next().unwrap().trim().to_string())
        .collect();
    assert!(interfaces.iter().all(|i| i == "lo"), "{interfaces:?}");
    // Read as bytes: command lines of other programs need not be text.
    let inside =
        String::from_utf8_lossy(&std::fs::read(w.game.join("cmdlines.txt")).unwrap_or_default())
            .into_owned();
    assert!(
        inside.contains("fake-dosbox"),
        "the sandboxed program read its own command line: {inside:?}"
    );
    assert!(
        !inside.contains(&marker),
        "a process outside the sandbox is visible inside it"
    );
    // The sandbox's process list is its own short one.
    let listed = out(&w, "procs.txt")
        .lines()
        .filter(|l| l.chars().all(|c| c.is_ascii_digit()))
        .count();
    assert!(listed <= 8, "{listed} processes are listed inside");
}

#[test]
fn a_private_tmp_hides_other_host_tmp_files() {
    if !sandbox_available() {
        return;
    }
    let Some(w) = world() else { return };
    let host_tmp_file = tempfile::NamedTempFile::new().unwrap();
    let name = host_tmp_file
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    run_stand_in(
        &w,
        "#!/bin/sh\nls -A /tmp > tmp.txt\n",
        &DosBoxHostAccess::none(),
    );
    assert!(!out(&w, "tmp.txt").contains(&name));
}

#[test]
fn an_inheritable_descriptor_does_not_reach_the_sandbox() {
    use std::os::fd::AsRawFd;
    if !sandbox_available() {
        return;
    }
    let Some(w) = world() else { return };
    // An inheritable (non-CLOEXEC) descriptor onto the canary, as a buggy
    // library could leave behind.
    let file = std::fs::File::open(w.canary_dir.join("secret.txt")).unwrap();
    let leaked = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 100) };
    assert!(leaked >= 100);

    // Control: the ordinary spawner leaks it, so the check below can fail.
    let control = w.game.join("control.txt");
    let control_cmd = crate::launch::process_spawn::PreparedProcessCommand {
        executable: "/bin/sh".into(),
        arguments: vec![
            "-c".into(),
            format!("ls -l /proc/self/fd > '{}'", control.display()).into(),
        ],
        working_directory: Some(w.game.clone()),
    };
    let mut watched = crate::launch::process_spawn::spawn_watched_process(&control_cmd).unwrap();
    while watched.poll().is_none() {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        std::fs::read_to_string(&control)
            .unwrap()
            .contains("secret.txt"),
        "control: the leak should be visible without the sandbox"
    );

    run_stand_in(
        &w,
        "#!/bin/sh\nls -l /proc/self/fd > fds.txt\n",
        &DosBoxHostAccess::none(),
    );
    unsafe { libc::close(leaked) };
    assert!(
        !out(&w, "fds.txt").contains("secret.txt"),
        "{}",
        out(&w, "fds.txt")
    );
}

// --- failing closed --------------------------------------------------------

#[test]
fn a_missing_bwrap_starts_nothing() {
    let Some(w) = world() else { return };
    let exe = stand_in(&w, "#!/bin/sh\ntouch ran.txt\n");
    let result = spawn_dosbox_with_bwrap(
        command_for(&exe, &w.game),
        &DosBoxHostAccess::none(),
        Path::new("/nonexistent/bwrap"),
    );
    assert!(matches!(
        result,
        Err(DosBoxLaunchSpawnError::Sandbox(
            DosBoxSandboxError::Unavailable(_)
        ))
    ));
    assert!(!w.game.join("ran.txt").exists());
}

#[test]
fn a_bwrap_that_cannot_build_the_sandbox_starts_nothing() {
    let Some(w) = world() else { return };
    let exe = stand_in(&w, "#!/bin/sh\ntouch ran.txt\n");
    // /usr/bin/false stands in for a bwrap that fails (for example userns off).
    let result = spawn_dosbox_with_bwrap(
        command_for(&exe, &w.game),
        &DosBoxHostAccess::none(),
        Path::new("/usr/bin/false"),
    );
    assert!(matches!(
        result,
        Err(DosBoxLaunchSpawnError::Sandbox(
            DosBoxSandboxError::Unavailable(_)
        ))
    ));
    assert!(!w.game.join("ran.txt").exists());
}

// --- argv shape and grant validation (no bwrap needed) ----------------------

fn plan(
    game: &str,
    exe: &str,
    access: &DosBoxHostAccess,
) -> Result<Vec<String>, DosBoxSandboxError> {
    let dir = tempfile::tempdir().unwrap();
    let exe_path = if exe.starts_with("/usr/") {
        PathBuf::from(exe)
    } else {
        let p = dir.path().join("dosbox");
        std::fs::write(&p, "x").unwrap();
        p
    };
    let command = command_for(&exe_path, Path::new(game));
    sandboxed_command(&command, access, Path::new(BWRAP_PATH)).map(|p| {
        p.arguments
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect()
    })
}

/// The reason a plan was refused. Panics if it was not refused.
fn refusal(game: &str, exe: &str, access: &DosBoxHostAccess) -> String {
    plan(game, exe, access)
        .expect_err("expected the sandbox plan to be refused")
        .detail()
        .to_string()
}

#[test]
fn the_argv_is_default_deny_with_only_the_game_folder_writable() {
    let args = plan(
        "/srv/games/Keen",
        &stand_in_emulator(),
        &DosBoxHostAccess::none(),
    )
    .unwrap();
    for required in [
        "--unshare-user",
        "--unshare-pid",
        "--unshare-net",
        "--unshare-ipc",
        "--disable-userns",
        "--new-session",
        "--clearenv",
    ] {
        assert!(args.contains(&required.to_string()), "{required}");
    }
    let binds: Vec<_> = args
        .windows(3)
        .filter(|w| w[0] == "--bind" || w[0] == "--ro-bind")
        .map(|w| (w[0].as_str(), w[1].as_str()))
        .collect();
    assert!(binds.contains(&("--bind", "/srv/games/Keen")));
    assert!(binds.contains(&("--ro-bind", "/usr")));
    // The only writable host bind is the game folder.
    assert_eq!(
        binds.iter().filter(|(kind, _)| *kind == "--bind").count(),
        1
    );
    assert!(!args.iter().any(|a| a == "/" || a == "/home" || a == "/etc"));
    let split = args.iter().position(|a| a == "--").unwrap();
    assert_eq!(args[split + 1], stand_in_emulator());
    assert_eq!(args[split + 2], "-conf");
    assert_eq!(args.len(), split + 4);
}

#[test]
fn an_executable_outside_usr_is_bound_read_only() {
    let args = plan("/srv/games/Keen", "/opt/dosbox", &DosBoxHostAccess::none()).unwrap();
    assert!(
        args.windows(2)
            .any(|w| w[0] == "--ro-bind" && w[1].ends_with("/dosbox"))
    );
}

#[test]
fn broad_or_hostile_grants_are_refused() {
    let none = DosBoxHostAccess::none();
    let home = std::env::var("HOME").unwrap();
    let parent_of_home = Path::new(&home)
        .parent()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    for (game, why) in [
        ("/home", "too broad"),
        ("/", "too broad"),
        ("/srv/../etc/Keen", "`..`"),
        ("relative/Keen", "not absolute"),
        (parent_of_home.as_str(), "contains the home folder"),
    ] {
        let detail = refusal(game, &stand_in_emulator(), &none);
        assert!(detail.contains(why), "{game}: {detail}");
    }
    let overlapping = DosBoxHostAccess {
        read_only_paths: vec![PathBuf::from("/srv/games/Keen/sub")],
        environment: vec![],
    };
    let detail = refusal("/srv/games/Keen", &stand_in_emulator(), &overlapping);
    assert!(detail.contains("overlaps the game folder"), "{detail}");
    let broad = DosBoxHostAccess {
        read_only_paths: vec![PathBuf::from("/home")],
        environment: vec![],
    };
    let detail = refusal("/srv/games/Keen", &stand_in_emulator(), &broad);
    assert!(detail.contains("too broad"), "{detail}");
    let path_override = DosBoxHostAccess {
        read_only_paths: vec![],
        environment: vec![("PATH".into(), "/tmp".into())],
    };
    let detail = refusal("/srv/games/Keen", &stand_in_emulator(), &path_override);
    assert!(detail.contains("fixed by the sandbox"), "{detail}");
}

#[test]
fn an_emulator_inside_the_game_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("Game");
    std::fs::create_dir(&game).unwrap();
    let exe = game.join("dosbox");
    std::fs::write(&exe, "x").unwrap();
    let command = command_for(&exe, &game);
    let error =
        sandboxed_command(&command, &DosBoxHostAccess::none(), Path::new(BWRAP_PATH)).unwrap_err();
    assert!(
        error.detail().contains("inside the game folder"),
        "{error:?}"
    );
}

#[test]
fn the_desktop_session_grant_lets_real_dosbox_open_a_window() {
    // Runs only inside a desktop or Xvfb session (DISPLAY set). The sandbox
    // gets the display socket and nothing else of the host.
    let access = DosBoxHostAccess::from_session_environment();
    if std::env::var_os("DISPLAY").is_none() || access.read_only_paths.is_empty() {
        eprintln!("SKIPPED (no X11 or Wayland session here)");
        return;
    }
    let Some(w) = ready() else { return };
    std::fs::write(
        w.game.join("dosbox.conf"),
        "[sdl]\nwaitonerror=false\n[autoexec]\nmount c .\nc:\necho up > ok.txt\nexit\n",
    )
    .unwrap();
    let mut process = spawn_dosbox(command_for(Path::new(REAL_DOSBOX), &w.game), &access)
        .expect("sandboxed spawn");
    let summary = wait(&mut process);
    assert!(out(&w, "OK.TXT").contains("up"), "{summary}");
}

#[test]
fn the_host_environment_is_not_readable_from_inside_the_sandbox() {
    if !sandbox_available() {
        return;
    }
    let Some(w) = world() else { return };
    // The test process has a real environment (HOME at least).
    assert!(std::env::var_os("HOME").is_some());
    run_stand_in(
        &w,
        "#!/bin/sh\ncat /proc/1/environ > pid1env.txt\ncat /proc/$PPID/environ > ppidenv.txt 2>/dev/null\n",
        &DosBoxHostAccess::none(),
    );
    assert_eq!(out(&w, "pid1env.txt"), "", "bwrap leaked its environment");
    assert!(!out(&w, "ppidenv.txt").contains(&std::env::var("HOME").unwrap()));
}

#[test]
fn system_locations_and_loader_variables_are_refused() {
    let none = DosBoxHostAccess::none();
    for game in [
        "/usr/lib/Keen",
        "/etc/games/Keen",
        "/var/games/Keen",
        "/opt/games/Keen",
    ] {
        let detail = refusal(game, &stand_in_emulator(), &none);
        assert!(
            detail.contains("inside a system location"),
            "{game}: {detail}"
        );
    }
    let preload = DosBoxHostAccess {
        read_only_paths: vec![],
        environment: vec![("LD_PRELOAD".into(), "/tmp/x.so".into())],
    };
    let detail = refusal("/srv/games/Keen", &stand_in_emulator(), &preload);
    assert!(detail.contains("what code the emulator loads"), "{detail}");
    // Control: the same plan with no hostile input succeeds, so each refusal
    // above is for its own stated reason and not a missing emulator.
    assert!(plan("/srv/games/Keen", &stand_in_emulator(), &none).is_ok());
}

#[test]
fn audio_is_not_part_of_the_default_session_grant() {
    let access = DosBoxHostAccess::from_session_environment();
    assert!(
        !access
            .read_only_paths
            .iter()
            .any(|p| p.to_string_lossy().contains("pulse"))
    );
    assert!(!access.environment.iter().any(|(k, _)| k == "PULSE_SERVER"));
}

#[test]
fn a_denied_sandbox_names_apparmor_and_the_scoped_fix() {
    let hint = sandbox_denial_hint(Some(true));
    assert!(hint.contains("apparmor_restrict_unprivileged_userns=1"));
    assert!(hint.contains("docs/DOSBOX_SANDBOX_UBUNTU.md"));
    assert!(hint.contains("never runs DOSBox without the sandbox"));
    for other in [Some(false), None] {
        let hint = sandbox_denial_hint(other);
        assert!(!hint.contains("AppArmor restricts"));
        assert!(hint.contains("never runs DOSBox without the sandbox"));
    }
}

/// Runs against the real `bwrap` only where CI has placed this test under an
/// AppArmor profile that denies it (`aa-exec -p unprivileged_userns`,
/// EMUWIZ_EXPECT_SANDBOX_DENIED=1): the probe fails with the actionable hint
/// and a launch starts nothing. That is an AppArmor denial, not a byte-exact
/// reproduction of where stock Ubuntu's denial strikes inside bwrap.
#[test]
fn stock_apparmor_denial_fails_closed_with_the_hint() {
    if std::env::var_os("EMUWIZ_EXPECT_SANDBOX_DENIED").is_none() {
        return;
    }
    let error = probe_sandbox(Path::new(BWRAP_PATH)).expect_err("stock AppArmor must deny bwrap");
    let detail = error.detail();
    assert!(
        detail.contains("AppArmor restricts unprivileged user namespaces"),
        "{error:?}"
    );
    // The refusal must come from a permission denial, not some other bwrap error.
    assert!(
        [
            "Operation not permitted",
            "Permission denied",
            "No permissions to create new namespace"
        ]
        .iter()
        .any(|cause| detail.contains(cause)),
        "{error:?}"
    );
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("Game");
    std::fs::create_dir(&game).unwrap();
    std::fs::write(
        game.join("dosbox.conf"),
        "[autoexec]\nmount c .\nc:\necho started > ran.txt\nexit\n",
    )
    .unwrap();
    let result = spawn_dosbox(command_for(Path::new(REAL_DOSBOX), &game), &headless());
    assert!(matches!(
        result,
        Err(DosBoxLaunchSpawnError::Sandbox(
            DosBoxSandboxError::Unavailable(_)
        ))
    ));
    assert!(!game.join("ran.txt").exists() && !game.join("RAN.TXT").exists());
}

// --- emulator path: regular files only, links refused with the real file named

fn exe_refusal(exe: &Path, game: &Path) -> Option<String> {
    sandboxed_command(
        &command_for(exe, game),
        &DosBoxHostAccess::none(),
        Path::new(BWRAP_PATH),
    )
    .err()
    .map(|e| e.detail().to_string())
}

struct LinkWorld {
    _dir: TempDir,
    root: PathBuf,
    game: PathBuf,
}

fn link_world() -> LinkWorld {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let game = root.join("games").join("Keen");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::create_dir_all(root.join("emu")).unwrap();
    std::fs::write(root.join("emu").join("dosbox-x"), "x").unwrap();
    LinkWorld {
        _dir: dir,
        root,
        game,
    }
}

#[test]
fn a_regular_emulator_file_is_accepted() {
    let w = link_world();
    assert_eq!(
        exe_refusal(&w.root.join("emu").join("dosbox-x"), &w.game),
        None
    );
}

#[test]
fn a_linked_emulator_is_refused_and_the_real_file_is_named() {
    let w = link_world();
    let real = w.root.join("emu").join("dosbox-x");
    // single link, and an alternatives-style chain (link -> link -> file)
    let single = w.root.join("dosbox");
    std::os::unix::fs::symlink(&real, &single).unwrap();
    std::fs::create_dir_all(w.root.join("alternatives")).unwrap();
    let middle = w.root.join("alternatives").join("dosbox");
    std::os::unix::fs::symlink(&real, &middle).unwrap();
    let chain = w.root.join("bin-dosbox");
    std::os::unix::fs::symlink(&middle, &chain).unwrap();
    for link in [single, chain] {
        let why = exe_refusal(&link, &w.game).expect("a link must be refused");
        assert!(why.contains("is a symbolic link"), "{why}");
        assert!(why.contains(&real.display().to_string()), "{why}");
    }
}

#[test]
fn a_dangling_link_and_a_missing_file_are_refused() {
    let w = link_world();
    let dangling = w.root.join("dosbox");
    std::os::unix::fs::symlink(w.root.join("gone"), &dangling).unwrap();
    let why = exe_refusal(&dangling, &w.game).unwrap();
    assert!(why.contains("target is missing"), "{why}");
    let why = exe_refusal(&w.root.join("nothing-here"), &w.game).unwrap();
    assert!(why.contains("is missing"), "{why}");
}

#[test]
fn a_snap_launcher_is_refused_with_a_remedy() {
    let w = link_world();
    std::fs::write(w.root.join("emu").join("snap"), "x").unwrap();
    let launcher = w.root.join("dosbox-x");
    std::os::unix::fs::symlink(w.root.join("emu").join("snap"), &launcher).unwrap();
    let why = exe_refusal(&launcher, &w.game).unwrap();
    assert!(why.contains("Snap launcher"), "{why}");
    assert!(why.contains("distribution's packages"), "{why}");
}

#[test]
fn a_linked_parent_folder_cannot_smuggle_the_emulator_into_the_game_folder() {
    // A regular file reached through a linked folder: before, only the last
    // component was checked, so a game-folder emulator passed the
    // "not inside the game folder" rule under another name.
    let w = link_world();
    std::fs::write(w.game.join("dosbox"), "x").unwrap();
    let alias = w.root.join("downloads");
    std::os::unix::fs::symlink(&w.game, &alias).unwrap();
    let why = exe_refusal(&alias.join("dosbox"), &w.game).expect("must be refused");
    assert!(why.contains("symbolic link folder"), "{why}");
    assert!(
        why.contains(&w.game.join("dosbox").display().to_string()),
        "{why}"
    );
}

// --- game folder: the rules also hold for the real path behind any link

#[test]
fn a_linked_parent_cannot_expose_the_home_folder() {
    // /x/lnk -> /x/homes and game folder /x/lnk/me, which is really the home folder.
    let w = link_world();
    let home = w.root.join("homes").join("me");
    std::fs::create_dir_all(&home).unwrap();
    let lnk = w.root.join("lnk");
    std::os::unix::fs::symlink(w.root.join("homes"), &lnk).unwrap();
    let exe = w.root.join("emu").join("dosbox-x");
    let why = resolved_game_refusal(&lnk.join("me"), &exe, Some(&home)).expect("must be refused");
    assert!(why.contains("contains the home folder"), "{why}");
    // a folder above the home, reached through the link, too
    let why = resolved_game_refusal(&lnk, &exe, Some(&home)).expect("must be refused");
    assert!(why.contains("contains the home folder"), "{why}");
}

#[test]
fn a_linked_parent_cannot_put_the_emulator_inside_the_game_folder() {
    // /x/lnk -> /x/games; game folder /x/lnk/Keen; emulator /x/games/Keen/dosbox.
    let w = link_world();
    let exe = w.game.join("dosbox");
    std::fs::write(&exe, "x").unwrap();
    let lnk = w.root.join("lnk");
    std::os::unix::fs::symlink(w.root.join("games"), &lnk).unwrap();
    let game = lnk.join("Keen");
    let why = exe_refusal(&exe, &game).expect("must be refused");
    assert!(why.contains("contains the DOSBox executable"), "{why}");
}

#[test]
fn a_linked_parent_cannot_expose_a_system_location() {
    let w = link_world();
    let lnk = w.root.join("sys");
    std::os::unix::fs::symlink("/usr/share", &lnk).unwrap();
    let why = resolved_game_refusal(&lnk.join("doc"), &w.root.join("emu").join("dosbox-x"), None)
        .expect("must be refused");
    assert!(why.contains("system location"), "{why}");
}

#[test]
fn a_linked_home_such_as_fedora_atomic_keeps_working() {
    // HOME=/x/home/me where /x/home -> /x/var/home: the real game folder is
    // under the real home, so the system-location rule does not apply.
    let w = link_world();
    let real_home = w.root.join("var").join("home").join("me");
    std::fs::create_dir_all(real_home.join("Games").join("Keen")).unwrap();
    std::os::unix::fs::symlink(w.root.join("var").join("home"), w.root.join("home")).unwrap();
    let home = w.root.join("home").join("me");
    let game = home.join("Games").join("Keen");
    let exe = w.root.join("emu").join("dosbox-x");
    assert_eq!(resolved_game_refusal(&game, &exe, Some(&home)), None);
    // the real system-location rule still applies outside the home
    assert!(in_system_location(Path::new("/var/home/me")));
}

#[test]
fn a_plain_game_folder_and_a_missing_one_pass_the_resolved_rules() {
    let w = link_world();
    let exe = w.root.join("emu").join("dosbox-x");
    assert_eq!(resolved_game_refusal(&w.game, &exe, None), None);
    assert_eq!(
        resolved_game_refusal(&w.root.join("not-yet"), &exe, None),
        None
    );
}

#[test]
fn the_bind_comes_from_the_resolved_folder_and_grants_are_checked_against_it() {
    let dir = tempfile::tempdir().unwrap();
    let real_parent = std::fs::canonicalize(dir.path()).unwrap().join("real");
    let game_real = real_parent.join("Game");
    std::fs::create_dir_all(&game_real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real_parent, &link).unwrap();
    // The game folder is reached through a linked parent.
    let game_via_link = link.join("Game");
    let exe = PathBuf::from(stand_in_emulator());

    let command = command_for(&exe, &game_via_link);
    let args: Vec<String> =
        sandboxed_command(&command, &DosBoxHostAccess::none(), Path::new(BWRAP_PATH))
            .unwrap()
            .arguments
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
    let bind = args.iter().position(|a| a == "--bind").unwrap();
    // Source is the real folder; the in-sandbox path is the one given.
    assert_eq!(args[bind + 1], game_real.to_string_lossy());
    assert_eq!(args[bind + 2], game_via_link.to_string_lossy());

    // A granted file that sits inside the real folder is an overlap even
    // though its path does not start with the linked game path.
    let grant = DosBoxHostAccess {
        read_only_paths: vec![game_real.join("sub").join("auth")],
        environment: vec![],
    };
    let error = sandboxed_command(&command, &grant, Path::new(BWRAP_PATH)).unwrap_err();
    assert!(
        error.detail().contains("overlaps the game folder"),
        "{error:?}"
    );
}

// --- a linked game folder: the merged view is the one writable bind ----------

#[test]
fn a_linked_game_binds_the_merged_view_and_never_the_real_folder() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let game = root.join("store/Keen");
    std::fs::create_dir_all(&game).unwrap();
    let layer = root.join("data/dos-overlays/k");
    let overlay = OverlayMount {
        real: game.clone(),
        lower: layer.join("lower"),
        upper: layer.join("upper"),
        work: layer.join("work"),
        merged: layer.join("merged"),
    };
    let exe = PathBuf::from(stand_in_emulator());
    let command = command_for(&exe, &game);
    let text = |arguments: &[OsString]| -> Vec<String> {
        arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    };

    // An ordinary (unlinked) game is exactly what it always was: bubblewrap
    // itself, the real folder as the one writable bind, no step before it.
    let plain =
        sandboxed_command(&command, &DosBoxHostAccess::none(), Path::new(BWRAP_PATH)).unwrap();
    assert_eq!(plain.executable, PathBuf::from(BWRAP_PATH));
    let plain_arguments = text(&plain.arguments);
    assert!(!plain_arguments.iter().any(|a| a == "--uid" || a == "-c"));
    let game_text = game.to_string_lossy().into_owned();
    assert!(
        plain_arguments
            .windows(3)
            .any(|w| w[0] == "--bind" && w[1] == game_text && w[2] == game_text)
    );

    // The linked game: the same sandbox behind the mount step.
    let linked = sandboxed_overlay_command(
        &command,
        &DosBoxHostAccess::none(),
        Path::new(BWRAP_PATH),
        &overlay,
    )
    .unwrap();
    assert_eq!(linked.executable, PathBuf::from("/usr/bin/env"));
    let arguments = text(&linked.arguments);
    let bwrap_at = arguments.iter().position(|a| a == BWRAP_PATH).unwrap();
    let (step, sandbox) = arguments.split_at(bwrap_at + 1);
    assert_eq!(step[0], "-i");
    assert_eq!(step[1], "/usr/bin/unshare");
    assert_eq!(step[step.len() - 6], "emuwiz-dos-overlay");
    assert_eq!(step[step.len() - 5], game_text);
    // The only writable bind is the merged view, at the game folder's path.
    let merged = overlay.merged.to_string_lossy().into_owned();
    let binds: Vec<_> = sandbox
        .windows(3)
        .filter(|w| w[0] == "--bind")
        .map(|w| (w[1].clone(), w[2].clone()))
        .collect();
    assert_eq!(binds, vec![(merged.clone(), game_text.clone())]);
    // Apart from that bind's source and the player's own user, the sandbox
    // is the unlinked one, argument for argument.
    let mut expected = plain_arguments.clone();
    let bind_at = expected.iter().position(|a| a == "--bind").unwrap();
    expected[bind_at + 1] = merged;
    let without_identity: Vec<String> = {
        let at = sandbox.iter().position(|a| a == "--uid").unwrap();
        assert_eq!(sandbox[at + 2], "--gid");
        let mut rest = sandbox.to_vec();
        rest.drain(at..at + 4);
        rest
    };
    assert_eq!(without_identity, expected);

    // Bubblewrap's own overlay: bubblewrap itself with no step before it,
    // the real folder only as the read-only lower layer, the kept changes
    // above it, shown at the game folder's path. No writable bind at all.
    let own = sandboxed_overlay_command_by(
        &command,
        &DosBoxHostAccess::none(),
        Path::new(BWRAP_PATH),
        &overlay,
        OverlayMechanism::Bubblewrap,
    )
    .unwrap();
    assert_eq!(own.executable, PathBuf::from(BWRAP_PATH));
    let own_arguments = text(&own.arguments);
    assert!(!own_arguments.iter().any(|a| a == "--bind" || a == "--uid"));
    let upper = overlay.upper.to_string_lossy().into_owned();
    let work = overlay.work.to_string_lossy().into_owned();
    let layered: Vec<String> = [
        "--overlay-src",
        game_text.as_str(),
        "--overlay",
        upper.as_str(),
        work.as_str(),
        game_text.as_str(),
    ]
    .iter()
    .map(|argument| (*argument).to_owned())
    .collect();
    assert!(
        own_arguments.windows(6).any(|w| w == layered.as_slice()),
        "{own_arguments:?}"
    );
    // Apart from how the game folder is put there, it is the unlinked
    // sandbox, argument for argument.
    let mut expected_own = plain_arguments.clone();
    let bind_at = expected_own.iter().position(|a| a == "--bind").unwrap();
    expected_own.splice(bind_at..bind_at + 3, layered);
    assert_eq!(own_arguments, expected_own);

    // EmuWiz's kept copy of the game folder (a computer that cannot layer
    // changes): the unlinked sandbox with the copy as the one writable bind
    // at the game folder's path. No step before it; the real folder is not
    // bound at all.
    let copy = root.join("data/dos-overlays/k/copy");
    let on_copy = sandboxed_overlay_command_by(
        &command,
        &DosBoxHostAccess::none(),
        Path::new(BWRAP_PATH),
        &OverlayMount {
            merged: copy.clone(),
            ..overlay.clone()
        },
        OverlayMechanism::FolderCopy,
    )
    .unwrap();
    assert_eq!(on_copy.executable, PathBuf::from(BWRAP_PATH));
    let mut expected_copy = plain_arguments.clone();
    let bind_at = expected_copy.iter().position(|a| a == "--bind").unwrap();
    expected_copy[bind_at + 1] = copy.to_string_lossy().into_owned();
    assert_eq!(text(&on_copy.arguments), expected_copy);

    // A layer made for another folder is refused.
    let mut other = overlay.clone();
    other.real = root.join("store/Other");
    assert!(matches!(
        sandboxed_overlay_command(
            &command,
            &DosBoxHostAccess::none(),
            Path::new(BWRAP_PATH),
            &other
        ),
        Err(DosBoxSandboxError::InvalidGrant(_))
    ));
}

/// The way a linked game's changes are layered is chosen by trying, in this
/// order; the mount step is not even tried when bubblewrap's own overlay
/// works, and when neither works the reason is the mount step's.
#[test]
fn the_overlay_mechanism_is_the_first_one_that_works_here() {
    let tried = std::cell::Cell::new(false);
    assert_eq!(
        choose_overlay_mechanism(
            || Ok::<(), &str>(()),
            || {
                tried.set(true);
                Ok(())
            }
        ),
        Ok(OverlayMechanism::Bubblewrap)
    );
    assert!(!tried.get());
    assert_eq!(
        choose_overlay_mechanism(|| Err("no --overlay-src"), || Ok(())),
        Ok(OverlayMechanism::Unshare)
    );
    assert_eq!(
        choose_overlay_mechanism(|| Err("no --overlay-src"), || Err("no user namespace")),
        Err("no user namespace")
    );
    assert_eq!(OverlayMechanism::Bubblewrap.word(), "bubblewrap-overlay");
    assert_eq!(OverlayMechanism::Unshare.word(), "unshare-overlay");
}
