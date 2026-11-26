//! `emuwiz-cli cheat-finder`: read-only memory search in a running game.
//!
//! Starts RetroArch in a private scratch session (its own folder, settings
//! copy and bus), never the user's real setup. Nothing is written to game
//! memory, saves, settings or the library database. Asking for help only
//! prints help.

use std::env;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use archivefs_core::cheat_finder::finder::{
    FinderArgs, FinderRun, Mode, Reply, default_scratch_parent, scratch_parent,
};
use archivefs_core::cheat_finder::profiles::{self, Basis, Measured, Profile};
use archivefs_core::cheat_finder::retroarch_stdin::FinderEnvironment;
use archivefs_core::cheat_finder::script::{Command, parse_line, parse_script};

const USAGE: &str = "\
emuwiz-cli cheat-finder <command>

  profiles [--json]                       the machines and cores the finder knows
  probe --profile <id> --content <file>   start, describe memory and frame counting, close
  find  --profile <id> --content <file>   search, typing commands at finder>
        [--script <file>]                 ... or reading them from a file

Options for probe and find:
  --json                 one JSON object per result
  --retroarch <file>     default /usr/games/retroarch
  --core <file>          default /usr/lib/x86_64-linux-gnu/libretro/<core>.so
  --seed-config <file>   a RetroArch config to copy settings from (only read)
  --firmware <file>      a firmware file to copy into scratch (repeatable)
  --scratch-parent <dir> where the session folder goes (default: the EmuWiz cache)
  --blind                diagnostic: use no frame counter, so steps are unverified

The game file is only read: the finder runs a copy. It never writes game
memory, freezes values, or loads or saves states. Results are addresses
only, not cheats. Type help at finder> for the search commands.";

type Outcome = Result<(), Box<dyn std::error::Error>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Parsed {
    Help,
    Profiles {
        json: bool,
    },
    Run {
        mode: Mode,
        profile: &'static Profile,
        content: PathBuf,
        script: Option<PathBuf>,
        json: bool,
        retroarch: Option<PathBuf>,
        core: Option<PathBuf>,
        seed_config: Option<PathBuf>,
        firmware: Vec<PathBuf>,
        scratch_parent: Option<PathBuf>,
        blind: bool,
    },
}

/// Parses without touching anything. Any `--help`, `-h` or `help` anywhere
/// means help, whatever else is given.
pub(crate) fn parse(args: &[String]) -> Result<Parsed, String> {
    if args.is_empty()
        || args
            .iter()
            .any(|a| matches!(a.as_str(), "--help" | "-h" | "help"))
    {
        return Ok(Parsed::Help);
    }
    let mut json = false;
    let mut blind = false;
    let mut profile = None;
    let mut content = None;
    let mut script = None;
    let mut retroarch = None;
    let mut core = None;
    let mut seed_config = None;
    let mut firmware = Vec::new();
    let mut scratch_parent = None;
    let mut command = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match arg.as_str() {
            "--json" => json = true,
            "--blind" => blind = true,
            "--profile" => {
                let id = value("--profile")?;
                profile = Some(profiles::by_id(&id).ok_or_else(|| {
                    format!(
                        "unknown profile {id:?}; known: {}",
                        profiles::PROFILES
                            .iter()
                            .map(|p| p.id)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?);
            }
            "--content" => content = Some(absolute(&value("--content")?)),
            "--script" => script = Some(absolute(&value("--script")?)),
            "--retroarch" => retroarch = Some(absolute(&value("--retroarch")?)),
            "--core" => core = Some(absolute(&value("--core")?)),
            "--seed-config" => seed_config = Some(absolute(&value("--seed-config")?)),
            "--firmware" => firmware.push(absolute(&value("--firmware")?)),
            "--scratch-parent" => scratch_parent = Some(absolute(&value("--scratch-parent")?)),
            other if other.starts_with('-') => {
                return Err(format!("unknown cheat-finder option {other:?}"));
            }
            other if command.is_none() => command = Some(other.to_string()),
            other => return Err(format!("unexpected {other:?}")),
        }
    }
    let mode = match command.as_deref() {
        Some("profiles") => return Ok(Parsed::Profiles { json }),
        Some("probe") => Mode::Probe,
        Some("find") => Mode::Find,
        Some(other) => return Err(format!("unknown cheat-finder command {other:?}")),
        None => return Err("give a command: profiles, probe or find".into()),
    };
    if mode == Mode::Probe && script.is_some() {
        return Err("--script is for find".into());
    }
    Ok(Parsed::Run {
        mode,
        profile: profile.ok_or("--profile is required")?,
        content: content.ok_or("--content is required")?,
        script,
        json,
        retroarch,
        core,
        seed_config,
        firmware,
        scratch_parent,
        blind,
    })
}

fn absolute(value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        env::current_dir().map(|d| d.join(&path)).unwrap_or(path)
    }
}

fn real_file(path: &Path, what: &str) -> Result<(), String> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() => Ok(()),
        _ => Err(format!("{what} {} is not a file", path.display())),
    }
}

/// Never panics: after the terminal is closed (SIGHUP) writes fail, and the
/// close step must still run.
fn print(reply: &Reply, json: bool) {
    let _ = if json {
        writeln!(std::io::stdout(), "{}", reply.json)
    } else {
        writeln!(std::io::stdout(), "{}", reply.text)
    };
}

fn say(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// The signal that asked the finder to stop (0: none). Set only by
/// [`on_stop_signal`], which does nothing else (async-signal-safe).
static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_stop_signal(sig: libc::c_int) {
    STOP_SIGNAL.store(sig, Ordering::SeqCst);
}

/// Ctrl+C (SIGINT), Ctrl+\\ (SIGQUIT), a closed terminal (SIGHUP) and SIGTERM
/// no longer end the finder on the spot, which left the session folder and
/// bus behind (F-finder-interrupt): they only set [`STOP_SIGNAL`], and the
/// finder then takes its normal close step (QUIT, at most one SIGTERM to
/// RetroArch, then the scratch folder is discarded or kept as evidence).
/// Further signals change nothing; the close step is bounded.
fn catch_stop_signals() {
    for sig in STOP_SIGNALS {
        // SAFETY: a zeroed sigaction with a handler that only stores to an
        // atomic is valid; sigaction has no other effect on this process.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_stop_signal as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

const STOP_SIGNALS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGQUIT, libc::SIGHUP, libc::SIGTERM];

/// The stop request, if any, as the signal's name.
fn stop_requested() -> Option<&'static str> {
    signal_name(STOP_SIGNAL.load(Ordering::SeqCst))
}

fn signal_name(sig: libc::c_int) -> Option<&'static str> {
    match sig {
        libc::SIGINT => Some("Ctrl+C (SIGINT)"),
        libc::SIGQUIT => Some("SIGQUIT"),
        libc::SIGHUP => Some("the terminal closing (SIGHUP)"),
        libc::SIGTERM => Some("SIGTERM"),
        _ => None,
    }
}

fn stopped_by(what: &str) -> String {
    format!(
        "Stopped by {what}. The game window was closed the normal way and the scratch session \
         was cleaned up (or kept as evidence, as the closing says)."
    )
}

fn measured(m: Measured) -> &'static str {
    match (m.spike, m.adapter) {
        (_, true) => "measured",
        (true, false) => "measured (spike only)",
        _ => "not measured",
    }
}

fn byte_order_text(p: &Profile) -> String {
    match p.byte_order {
        (_, Basis::NotMeasured) => "not measured".to_string(),
        (o, _) => format!("{o:?}").to_lowercase(),
    }
}

/// One profile for `profiles --json`. `support` is the plain status
/// (as before); `not_working_yet` is its own field.
fn profile_json(p: &Profile) -> serde_json::Value {
    serde_json::json!({
        "event": "profile", "id": p.id, "title": p.title, "core": p.core_file,
        "support": p.support.word(), "not_working_yet": p.not_working_yet,
        "byte_order": byte_order_text(p),
        "read": measured(p.capabilities.read),
        "pause": measured(p.capabilities.pause),
        "frame_advance": measured(p.capabilities.frame_advance),
        "refusal": p.find_refusal, "notes": p.notes,
    })
}

fn profiles_out(json: bool) {
    for p in profiles::PROFILES {
        let support = p.status_label();
        let order = byte_order_text(p);
        if json {
            println!("{}", profile_json(p));
        } else {
            println!("{} — {} [{support}]", p.id, p.title);
            println!(
                "  read {}, pause {}, single frames {}, byte order {order}",
                measured(p.capabilities.read),
                measured(p.capabilities.pause),
                measured(p.capabilities.frame_advance)
            );
            if let Some(r) = p.find_refusal {
                println!("  {r}");
            }
        }
    }
}

pub fn run(args: Vec<String>) -> Outcome {
    let parsed = parse(&args).map_err(|e| format!("{e}\n\n{USAGE}"))?;
    let (
        mode,
        profile,
        content,
        script,
        json,
        retroarch,
        core,
        seed_config,
        firmware,
        parent,
        blind,
    ) = match parsed {
        Parsed::Help => {
            println!("{USAGE}");
            return Ok(());
        }
        Parsed::Profiles { json } => {
            profiles_out(json);
            return Ok(());
        }
        Parsed::Run {
            mode,
            profile,
            content,
            script,
            json,
            retroarch,
            core,
            seed_config,
            firmware,
            scratch_parent,
            blind,
        } => (
            mode,
            profile,
            content,
            script,
            json,
            retroarch,
            core,
            seed_config,
            firmware,
            scratch_parent,
            blind,
        ),
    };
    // A bad script is refused before anything starts.
    let commands = match &script {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("script {}: {e}", path.display()))?;
            Some(
                parse_script(&text)
                    .map_err(|(line, e)| format!("script {} line {line}: {e}", path.display()))?,
            )
        }
        None => None,
    };
    let retroarch = retroarch.unwrap_or_else(|| PathBuf::from("/usr/games/retroarch"));
    let core = core.unwrap_or_else(|| {
        PathBuf::from(format!(
            "/usr/lib/x86_64-linux-gnu/libretro/{}.so",
            profile.core_file
        ))
    });
    real_file(&retroarch, "RetroArch")?;
    real_file(&core, "core")?;
    let parent = scratch_parent(parent, default_scratch_parent)?;
    let environment = FinderEnvironment::from_process();
    catch_stop_signals();
    let mut run = match FinderRun::start(FinderArgs {
        profile,
        mode,
        retroarch,
        core,
        content,
        seed_config,
        firmware,
        scratch_parent: parent,
        environment,
        blind,
        // RetroArch's last output on a start failure: only with --debug.
        diagnostics: log::log_enabled!(log::Level::Debug),
        // Kept on disk whenever a session fails (the closing says where).
        kept_logs: archivefs_core::cheat_finder::kept_log::default_kept_logs_dir(),
    }) {
        Ok(r) => r,
        Err(f) => {
            if let Some(closing) = &f.closing {
                print(closing, json);
            }
            if let Some(tail) = &f.diagnostics {
                eprintln!("{tail}");
            }
            return Err(f.reason.into());
        }
    };
    print(&run.started, json);
    if mode == Mode::Find && stop_requested().is_none() {
        match commands {
            Some(commands) => {
                for (line, cmd) in commands {
                    if stop_requested().is_some() {
                        break;
                    }
                    if !json {
                        println!("finder> {}", describe(&cmd));
                    }
                    if cmd == Command::Quit {
                        break;
                    }
                    match run.run(&cmd) {
                        Ok(reply) => print(&reply, json),
                        Err(e) => {
                            // A script stops at its first failed command.
                            let closing = run.close();
                            print(&closing, json);
                            return Err(format!("script line {line}: {e}").into());
                        }
                    }
                }
            }
            None => interactive(&mut run, json),
        }
    }
    if let Some(what) = stop_requested() {
        say("Stopping: closing the game window and cleaning up…");
        print(&run.close(), json);
        return Err(stopped_by(what).into());
    }
    print(&run.close(), json);
    Ok(())
}

fn describe(cmd: &Command) -> String {
    format!("{cmd:?}").to_lowercase()
}

/// Lines typed at `finder>`, read on their own thread so that a stop signal
/// is noticed within [`STOP_POLL`] even while nothing is typed. `None` ends
/// input (end of file or a read error).
fn typed_lines() -> mpsc::Receiver<Option<String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        loop {
            let mut line = String::new();
            let got = match stdin.lock().read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line),
            };
            let end = got.is_none();
            if tx.send(got).is_err() || end {
                break;
            }
        }
    });
    rx
}

const STOP_POLL: Duration = Duration::from_millis(100);

fn interactive(run: &mut FinderRun, json: bool) {
    let lines = typed_lines();
    let mut ty = None;
    loop {
        let _ = write!(std::io::stdout(), "finder> ");
        let _ = std::io::stdout().flush();
        let line = loop {
            if stop_requested().is_some() {
                return;
            }
            match lines.recv_timeout(STOP_POLL) {
                Ok(line) => break line,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        };
        let Some(line) = line else { break };
        match parse_line(&line, ty) {
            Ok(None) => {}
            Ok(Some(Command::Quit)) => break,
            Ok(Some(cmd)) => match run.run(&cmd) {
                Ok(reply) => {
                    if let Command::Start { ty: t, .. } = cmd {
                        ty = Some(t);
                    }
                    print(&reply, json);
                }
                Err(e) => say(&e.to_string()),
            },
            Err(e) => say(&e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Parsed, String> {
        parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn every_caught_stop_signal_has_a_name_and_others_do_not() {
        for sig in STOP_SIGNALS {
            assert!(signal_name(sig).is_some(), "{sig}");
        }
        assert_eq!(signal_name(0), None);
        assert_eq!(signal_name(libc::SIGUSR1), None);
        assert!(stopped_by("Ctrl+C (SIGINT)").contains("cleaned up"));
    }

    #[test]
    fn help_anywhere_only_prints_help() {
        for args in [
            &[][..],
            &["--help"],
            &["-h"],
            &["help"],
            &["find", "--help"],
            &[
                "probe",
                "--profile",
                "spectrum-48k-fuse",
                "--content",
                "/g.tzx",
                "-h",
            ],
            &["find", "--profile", "no-such", "help"],
            &["--bogus", "--help"],
        ] {
            assert_eq!(p(args), Ok(Parsed::Help), "{args:?}");
        }
    }

    #[test]
    fn find_and_probe_need_a_profile_and_content() {
        assert!(
            p(&["find", "--content", "/g.tzx"])
                .unwrap_err()
                .contains("--profile")
        );
        assert!(
            p(&["find", "--profile", "spectrum-48k-fuse"])
                .unwrap_err()
                .contains("--content")
        );
        assert!(
            p(&["find", "--profile", "game_boy_advance", "--content", "/g"])
                .unwrap_err()
                .contains("unknown profile")
        );
        assert!(
            p(&[
                "probe",
                "--profile",
                "spectrum-48k-fuse",
                "--content",
                "/g",
                "--script",
                "/s"
            ])
            .is_err()
        );
        assert!(
            p(&["poke"])
                .unwrap_err()
                .contains("unknown cheat-finder command")
        );
    }

    #[test]
    fn blind_is_off_unless_asked_for() {
        let base = [
            "find",
            "--profile",
            "spectrum-48k-fuse",
            "--content",
            "/g.tzx",
        ];
        match p(&base).unwrap() {
            Parsed::Run { blind, mode, .. } => {
                assert!(!blind);
                assert_eq!(mode, Mode::Find);
            }
            other => panic!("{other:?}"),
        }
        let mut with = base.to_vec();
        with.push("--blind");
        assert!(matches!(p(&with).unwrap(), Parsed::Run { blind: true, .. }));
    }

    #[test]
    fn profiles_lists_without_starting_anything() {
        assert_eq!(
            p(&["profiles", "--json"]),
            Ok(Parsed::Profiles { json: true })
        );
    }

    #[test]
    fn profiles_json_keeps_the_plain_status_and_says_not_working_yet_apart() {
        let by = |id| profile_json(profiles::by_id(id).unwrap());
        let mgba = by("game-boy-mgba");
        assert_eq!(mgba["support"], "probe only");
        assert_eq!(mgba["not_working_yet"], true);
        let spectrum = by("spectrum-48k-fuse");
        assert_eq!(spectrum["support"], "supported");
        assert_eq!(spectrum["not_working_yet"], false);
        for p in profiles::PROFILES {
            assert_eq!(profile_json(p)["support"], p.support.word(), "{}", p.id);
        }
    }

    #[test]
    fn the_default_scratch_parent_may_run_through_a_link() {
        use archivefs_core::cheat_finder::scratch_cleanup::ScratchFolder;
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let real_root = std::fs::canonicalize(root.path()).unwrap();
        std::fs::set_permissions(&real_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cache = real_root.join("real-cache");
        std::fs::create_dir(&cache).unwrap();
        let link = real_root.join("cache-link");
        std::os::unix::fs::symlink(&cache, &link).unwrap();
        let wanted = link.join("emuwiz").join("cheat-finder");
        let resolved = scratch_parent(None, || Ok(wanted.clone())).unwrap();
        assert_eq!(resolved, cache.join("emuwiz").join("cheat-finder"));
        let mode = std::fs::metadata(&resolved).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let s = ScratchFolder::create(&resolved).expect("the resolved default is accepted");
        assert!(s.folder().starts_with(&resolved));
        drop(s);
    }

    #[test]
    fn a_given_scratch_parent_through_a_link_is_refused() {
        use archivefs_core::cheat_finder::scratch_cleanup::ScratchFolder;
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let real_root = std::fs::canonicalize(root.path()).unwrap();
        std::fs::set_permissions(&real_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let target = real_root.join("target");
        std::fs::create_dir(&target).unwrap();
        let inner = target.join("inner");
        std::fs::create_dir(&inner).unwrap();
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&target, real_root.join("link")).unwrap();
        let given = real_root.join("link").join("inner");
        let used = scratch_parent(Some(given.clone()), || panic!("default not used")).unwrap();
        assert_eq!(used, given, "a given path is never resolved");
        let err = ScratchFolder::create(&used).unwrap_err();
        assert!(err.contains("not its real path"), "{err}");
        assert_eq!(
            std::fs::read_dir(&inner).unwrap().count(),
            0,
            "nothing created"
        );
        // A given path that does not exist is not created.
        let missing = real_root.join("missing");
        assert_eq!(
            scratch_parent(Some(missing.clone()), || unreachable!()).unwrap(),
            missing
        );
        assert!(!missing.exists());
    }
}
