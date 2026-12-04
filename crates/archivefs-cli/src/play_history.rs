//! `play-history`: list, clear and switch EmuWiz's local record of the games
//! it started.
//!
//! A thin front end over `archivefs_core::save_continuity::play_history`.
//! Listing, status and the clear preview change nothing. Clearing and
//! switching touch only EmuWiz's own save-continuity folder: no database,
//! no emulator settings, no save, no game file. Nothing is sent anywhere.
use archivefs_core::daedalus::history::readable_time;
use archivefs_core::save_continuity::play_history::{PlayEntry, PlayHistory};

pub const HELP: &str = "  play-history [list] [--limit N] [--json]
                             Show the games EmuWiz started, newest first (default 50): when, on
                             which emulator, for how long, and how each ended. Read-only.
                             Kept on this computer only.
  play-history status        Say whether play history is on and how much is kept. Read-only.
  play-history clear [--yes] Say how many entries would be removed; with --yes, remove them.
                             A game still running keeps its entry. The last session of each
                             emulator is kept, not shown, for save protection and crash
                             detection. The on/off switch is kept.
  play-history off | on      Stop or resume play history. While off nothing is shown, and of
                             the games started since, only what save protection needs is kept.
                             What was kept before stays until it is cleared.
  play-history --help        Show this help.";

/// Said wherever keeping or clearing is explained.
const SAVE_SAFETY_KEPT: &str = "The last session of each emulator is always kept, not shown, \
     so save protection and crash detection work whether play history is on or off. \
     The Save Continuity page (and `continuity sessions`) lists them by emulator and outcome, \
     without the game.";

const DEFAULT_LIMIT: usize = 50;

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Help,
    List { json: bool, limit: usize },
    Status,
    Clear { yes: bool },
    Switch { on: bool },
}

fn usage(problem: impl std::fmt::Display) -> String {
    format!("{problem}\n\n{HELP}")
}

fn parse(args: &[String]) -> Result<Request, String> {
    let mut json = false;
    let mut yes = false;
    let mut limit = None;
    let mut words = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--json" if !json => json = true,
            "--yes" if !yes => yes = true,
            "--limit" if limit.is_none() => {
                let value = iter.next().ok_or_else(|| usage("--limit needs a number"))?;
                limit = Some(
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|limit| *limit > 0)
                        .ok_or_else(|| usage("--limit needs a whole number above 0"))?,
                );
            }
            "--json" | "--yes" | "--limit" => {
                return Err(usage(format!("{arg} was given more than once")));
            }
            other => words.push(other),
        }
    }
    let request = match words.as_slice() {
        ["--help" | "-h" | "help"] => Request::Help,
        [] | ["list"] => Request::List {
            json,
            limit: limit.unwrap_or(DEFAULT_LIMIT),
        },
        ["status"] => Request::Status,
        ["clear"] => Request::Clear { yes },
        ["on"] => Request::Switch { on: true },
        ["off"] => Request::Switch { on: false },
        _ => return Err(usage("not a play-history command")),
    };
    let listing = matches!(request, Request::List { .. });
    if (json || limit.is_some()) && !listing {
        return Err(usage("--json and --limit apply to list only"));
    }
    if yes && !matches!(request, Request::Clear { .. }) {
        return Err(usage("--yes applies to clear only"));
    }
    Ok(request)
}

fn entries(count: usize) -> String {
    if count == 1 {
        "1 entry".to_string()
    } else {
        format!("{count} entries")
    }
}

fn duration(seconds: i64) -> String {
    match seconds {
        _ if seconds < 60 => format!("{seconds}s"),
        _ if seconds < 3600 => format!("{}m", seconds / 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

fn line(entry: &PlayEntry) -> String {
    let title = if entry.title.is_empty() {
        "(no title recorded)"
    } else {
        &entry.title
    };
    let mut on = if entry.emulator.is_empty() {
        "an emulator EmuWiz did not name".to_string()
    } else {
        entry.emulator.clone()
    };
    if let Some(core) = &entry.core {
        on.push_str(&format!(" ({core})"));
    }
    let library = entry
        .library_id
        .map(|id| format!(" [library #{id}]"))
        .unwrap_or_default();
    let length = entry
        .duration_seconds
        .map(|seconds| format!(", {}", duration(seconds)))
        .unwrap_or_default();
    format!(
        "{}  {title}{library} on {on}{length}: {}",
        readable_time(entry.requested_unix.max(0) as u64),
        entry.outcome_words
    )
}

fn execute(request: Request, history: &PlayHistory) -> Result<String, String> {
    Ok(match request {
        Request::Help => HELP.to_string(),
        Request::List { json: true, limit } => serde_json::to_string_pretty(&serde_json::json!({
            "recording": history.is_enabled(),
            "save_safety_records_kept": true,
            "entries": history.recent(limit),
        }))
        .map_err(|error| error.to_string())?,
        Request::List { json: false, limit } => {
            let mut out = String::from("EmuWiz play history (kept on this computer only)\n");
            out.push_str(if history.is_enabled() {
                "Play history is on.\n"
            } else {
                "Play history is off: nothing is shown, and of the games started since, only \
                 what save protection needs is kept.\n"
            });
            let listed = history.recent(limit);
            if listed.is_empty() {
                out.push_str("\nNo game is on record.\n");
            } else {
                out.push('\n');
                for entry in &listed {
                    out.push_str(&line(entry));
                    out.push('\n');
                }
            }
            out
        }
        Request::Status => {
            let summary = history.summary();
            let limits = history.limits();
            let mut out = format!(
                "Play history is {}.\nKept: {} ({} for a game still running).\n\
                 Limit: the newest {} entries, {} MiB in total; older finished ones are removed.\n\
                 {SAVE_SAFETY_KEPT}",
                if history.is_enabled() { "on" } else { "off" },
                entries(summary.clearable + summary.open),
                summary.open,
                limits.max_records,
                limits.max_bytes / (1024 * 1024)
            );
            if summary.unreadable > 0 {
                out.push_str(&format!(
                    "\n{} cannot be read and {} not shown.",
                    entries(summary.unreadable),
                    if summary.unreadable == 1 { "is" } else { "are" }
                ));
            }
            out
        }
        Request::Clear { yes: false } => {
            let summary = history.summary();
            format!(
                "Clearing would remove {} of play history{}. Nothing was removed.\n\
                 Run `play-history clear --yes` to remove {}.",
                entries(summary.clearable),
                if summary.open > 0 {
                    format!(
                        " and keep {} for a game still running",
                        entries(summary.open)
                    )
                } else {
                    String::new()
                },
                if summary.clearable == 1 { "it" } else { "them" }
            ) + "\n"
                + SAVE_SAFETY_KEPT
        }
        Request::Clear { yes: true } => {
            let outcome = history.clear().map_err(|error| error.to_string())?;
            let mut out = format!("Removed {} of play history.", entries(outcome.removed));
            if outcome.kept_open > 0 {
                out.push_str(&format!(
                    " Kept {} for a game still running.",
                    entries(outcome.kept_open)
                ));
            }
            if outcome.kept_for_save_safety > 0 {
                out.push_str(
                    " The last session of each emulator is kept, not shown, for save safety.",
                );
            }
            if outcome.failed > 0 {
                return Err(format!(
                    "{out} {} could not be removed and {} left as {}.",
                    entries(outcome.failed),
                    if outcome.failed == 1 { "was" } else { "were" },
                    if outcome.failed == 1 {
                        "it was"
                    } else {
                        "they were"
                    }
                ));
            }
            out
        }
        Request::Switch { on } => {
            history.set_enabled(on).map_err(|error| error.to_string())?;
            if on {
                "Play history is on.".to_string()
            } else {
                format!(
                    "Play history is off. What is already stored is kept, not shown, until \
                     `play-history clear --yes` removes it. {SAVE_SAFETY_KEPT}"
                )
            }
        }
    })
}

pub fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let request = parse(&args)?;
    if request == Request::Help {
        println!("{HELP}");
        return Ok(());
    }
    let history = PlayHistory::open_default().map_err(|error| error.to_string())?;
    println!("{}", execute(request, &history)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::save_continuity::session::{SessionGame, SessionJournal, SessionLaunch};

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn requests_are_parsed_strictly() {
        assert_eq!(
            parse(&args(&[])),
            Ok(Request::List {
                json: false,
                limit: DEFAULT_LIMIT
            })
        );
        assert_eq!(
            parse(&args(&["list", "--json", "--limit", "5"])),
            Ok(Request::List {
                json: true,
                limit: 5
            })
        );
        assert_eq!(parse(&args(&["clear"])), Ok(Request::Clear { yes: false }));
        assert_eq!(
            parse(&args(&["clear", "--yes"])),
            Ok(Request::Clear { yes: true })
        );
        assert_eq!(parse(&args(&["off"])), Ok(Request::Switch { on: false }));
        assert_eq!(parse(&args(&["--help"])), Ok(Request::Help));
        for bad in [
            &["status", "--json"][..],
            &["on", "--yes"],
            &["list", "--limit", "0"],
            &["list", "--limit"],
            &["clear", "--yes", "--yes"],
            &["delete"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn clear_says_how_many_go_and_removes_only_with_yes() {
        let dir = tempfile::tempdir().unwrap();
        let journal = SessionJournal::open(dir.path(), "dev").unwrap();
        for title in ["Alpha", "Beta"] {
            let record = journal
                .request(
                    SessionGame {
                        library_id: Some(3),
                        title: title.into(),
                        ..Default::default()
                    },
                    SessionLaunch {
                        emulator: "RetroArch".into(),
                        ..Default::default()
                    },
                    Vec::new(),
                )
                .unwrap();
            journal
                .mark_never_started(&record.session_id, "test")
                .unwrap();
        }
        let history = PlayHistory::at(dir.path());
        let listed = execute(
            Request::List {
                json: false,
                limit: 10,
            },
            &history,
        )
        .unwrap();
        assert!(listed.contains("Play history is on."), "{listed}");
        assert!(
            listed.contains("Beta [library #3] on RetroArch"),
            "{listed}"
        );

        let preview = execute(Request::Clear { yes: false }, &history).unwrap();
        assert!(preview.contains("would remove 2 entries"), "{preview}");
        assert_eq!(history.recent(10).len(), 2);

        assert_eq!(
            execute(Request::Clear { yes: true }, &history).unwrap(),
            "Removed 2 entries of play history."
        );
        assert!(history.recent(10).is_empty());

        execute(Request::Switch { on: false }, &history).unwrap();
        assert!(!history.is_enabled());
        let status = execute(Request::Status, &history).unwrap();
        assert!(status.starts_with("Play history is off."), "{status}");
        assert!(status.contains("save protection"), "{status}");
    }
}
