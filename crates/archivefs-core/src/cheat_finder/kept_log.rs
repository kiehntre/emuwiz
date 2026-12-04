//! RetroArch's output from a failed finder session, kept outside scratch.
//!
//! **Tier A, for the reviewer.** Written before the session's scratch
//! folder is discarded, so a crash leaves evidence behind. This code only
//! creates: one new file per failed session, never overwritten, never
//! deleted (there is no delete or prune here). It is bounded: each file is
//! at most [`KEPT_LOG_LIMIT`] bytes, and once the folder holds
//! [`KEPT_LOGS_MAX`] kept logs no more are written; the refusal says so and
//! names the folder, so nothing is lost silently.
//!
//! Folder: `$XDG_STATE_HOME/emuwiz/cheat-finder-logs` (absolute values
//! only), else `$HOME/.local/state/emuwiz/cheat-finder-logs`. Created 0700
//! if missing; it must be a real folder (not a link) owned by this user.
//! Files: `<session folder name>.log`, mode 0600, `create_new`, no-follow.
//!
//! Isolation: this folder follows `XDG_STATE_HOME` (else `HOME`), not the
//! `EMUWIZ_*` variables. A test or acceptance run in a scratch profile must
//! therefore set `XDG_STATE_HOME` inside that profile too, or failed
//! sessions write here into the real home.
//!
//! Credentials: lines that may hold one are redacted ([`redact_credentials`])
//! before anything is kept or shown. This is best-effort protection: it
//! catches common forms (key words, URL user info, a header whose value is
//! on the next line), not every possible credential format.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

/// Most bytes written to one kept log.
pub const KEPT_LOG_LIMIT: usize = 1024 * 1024;
/// Most kept logs in the folder; past this nothing more is written.
pub const KEPT_LOGS_MAX: usize = 50;
/// Most lines kept from each RetroArch output source in a kept log.
pub const KEPT_LOG_LINES: usize = 2000;

/// `$XDG_STATE_HOME/emuwiz/cheat-finder-logs`, else
/// `$HOME/.local/state/emuwiz/cheat-finder-logs` (absolute values only).
pub fn default_kept_logs_dir() -> Result<PathBuf, String> {
    let base = match std::env::var_os("XDG_STATE_HOME").map(PathBuf::from) {
        Some(p) if p.is_absolute() => p,
        _ => match std::env::var_os("HOME").map(PathBuf::from) {
            Some(h) if h.is_absolute() => h.join(".local/state"),
            _ => return Err("neither XDG_STATE_HOME nor HOME is an absolute path".into()),
        },
    };
    Ok(base.join("emuwiz").join("cheat-finder-logs"))
}

fn is_kept_log(name: &str) -> bool {
    name.starts_with("session-") && name.ends_with(".log")
}

/// Writes `text` (cut to [`KEPT_LOG_LIMIT`] bytes, keeping its end) to
/// `dir/<session>.log`. Returns the file's path, or why it was not kept.
pub fn keep(dir: &Path, session: &str, text: &str) -> Result<PathBuf, String> {
    keep_as(dir, session, ".log", text)
}

/// Phase 2 R3: a write session's serious-failure evidence, in
/// `dir/<session>.write-evidence.log`, kept the same way as [`keep`] (new
/// file only, never overwritten or deleted, redacted, and counted in the
/// same [`KEPT_LOGS_MAX`] allowance). A session keeps at most one: its
/// write lock closes on the first serious failure.
pub fn keep_evidence(dir: &Path, session: &str, text: &str) -> Result<PathBuf, String> {
    keep_as(dir, session, ".write-evidence.log", text)
}

fn keep_as(dir: &Path, session: &str, suffix: &str, text: &str) -> Result<PathBuf, String> {
    if !dir.is_absolute() {
        return Err(format!("{} is not an absolute path", dir.display()));
    }
    if session.is_empty()
        || !session.starts_with("session-")
        || !session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(format!("{session:?} is not a session folder name"));
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let meta = fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != me {
        return Err(format!(
            "{} is not a real folder owned by this user",
            dir.display()
        ));
    }
    let count = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().is_some_and(is_kept_log))
        .count();
    if count >= KEPT_LOGS_MAX {
        return Err(format!(
            "{} already holds {count} kept logs (the most kept); remove old ones to keep new ones",
            dir.display()
        ));
    }
    let path = dir.join(format!("{session}{suffix}"));
    let text = redact_credentials(text);
    let bytes = text.as_bytes();
    let start = bytes.len().saturating_sub(KEPT_LOG_LIMIT);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(&bytes[start..])
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("{}: {e} (the file may be incomplete)", path.display()))?;
    Ok(path)
}

/// Words that mark a line which may hold a credential: matched as whole
/// words of a line, ignoring case (words are split at anything that is not
/// a letter or digit, so `webdav_password` and `X-Auth-Token` both match).
const CREDENTIAL_WORDS: [&str; 14] = [
    "password",
    "passwd",
    "passphrase",
    "pwd",
    "psk",
    "token",
    "secret",
    "apikey",
    "auth",
    "authorization",
    "bearer",
    "cookie",
    "credential",
    "credentials",
];

/// Two-word names (`api_key`, `api-key`, `private key`, `session key`).
const CREDENTIAL_PAIRS: [(&str, &str); 3] =
    [("api", "key"), ("private", "key"), ("session", "key")];

/// The replacement for a line that may hold a credential.
pub const REDACTED_LINE: &str = "[line removed: it may hold a credential]";

/// True when a line names a credential (see [`CREDENTIAL_WORDS`]).
fn names_credential(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| CREDENTIAL_WORDS.contains(w))
        || words
            .windows(2)
            .any(|pair| CREDENTIAL_PAIRS.contains(&(pair[0], pair[1])))
}

/// A line naming a credential whose value is not on it (it ends with `:`
/// or `=`), as in a header split over two lines: the next line is removed
/// too.
fn value_follows(line: &str) -> bool {
    let t = line.trim_end();
    t.ends_with(':') || t.ends_with('=')
}

/// `line` with the user info of every URL (`scheme://user:pw@host`)
/// replaced by `[removed]@`.
fn redact_url_user_info(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        // The authority ends at the first '/', '?', '#' or whitespace.
        let end = tail
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(i) => {
                out.push_str("[removed]@");
                out.push_str(&authority[i + 1..]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// `text` with every line that may hold a credential replaced by
/// [`REDACTED_LINE`], and URL user info removed. Best-effort (see the
/// module notes).
pub fn redact_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut remove_next = false;
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let named = names_credential(body);
        if named || remove_next {
            out.push_str(REDACTED_LINE);
            remove_next = named && value_follows(body);
        } else {
            out.push_str(&redact_url_user_info(body));
        }
        if line.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// One sentence for people about a kept (or not kept) log.
pub fn notice(kept: &Result<PathBuf, String>) -> String {
    match kept {
        Ok(path) => format!("RetroArch's output was kept in {}.", path.display()),
        Err(why) => format!("RetroArch's output could not be kept: {why}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn keeps_one_new_private_file_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        let path = keep(&logs, "session-00ff", "stderr line\nlog line\n").unwrap();
        assert_eq!(path, logs.join("session-00ff.log"));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "stderr line\nlog line\n"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&logs).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // A second write for the same session is refused; the first stays.
        assert!(keep(&logs, "session-00ff", "other").is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "stderr line\nlog line\n"
        );
    }

    #[test]
    fn is_bounded_in_size_and_keeps_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("{}END", "x".repeat(KEPT_LOG_LIMIT + 10));
        let path = keep(dir.path(), "session-1", &text).unwrap();
        let kept = fs::read_to_string(path).unwrap();
        assert_eq!(kept.len(), KEPT_LOG_LIMIT);
        assert!(kept.ends_with("END"));
    }

    #[test]
    fn a_full_folder_refuses_and_says_so_without_deleting() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..KEPT_LOGS_MAX {
            keep(dir.path(), &format!("session-{i}"), "x").unwrap();
        }
        let err = keep(dir.path(), "session-new", "x").unwrap_err();
        assert!(err.contains("most kept"), "{err}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), KEPT_LOGS_MAX);
        assert!(notice(&Err(err)).starts_with("RetroArch's output could not be kept:"));
    }

    #[test]
    fn lines_that_may_hold_a_credential_are_never_kept() {
        let dir = tempfile::tempdir().unwrap();
        let text =
            "[INFO] core loaded\n[INFO] webdav_password = hunter2\nAuthorization: Bearer x\nend\n";
        let path = keep(dir.path(), "session-2", text).unwrap();
        let kept = fs::read_to_string(path).unwrap();
        assert!(
            !kept.contains("hunter2") && !kept.contains("Bearer"),
            "{kept}"
        );
        assert!(
            kept.contains("[INFO] core loaded\n") && kept.ends_with("end\n"),
            "{kept}"
        );
        assert_eq!(kept.matches(REDACTED_LINE).count(), 2, "{kept}");
    }

    #[test]
    fn url_user_info_split_headers_and_more_names_are_redacted() {
        let r = redact_credentials(
            "fetch https://alice:pw@dav.example/x and ftp://bob@h.example\n\
             Authorization:\n\
             Bearer abc.def\n\
             after the header\n\
             wifi PSK hunter3\n\
             X-Auth-Token: t1\n\
             cfg api_key = k1\n\
             pwd=p2\n",
        );
        for (i, word) in ["alice", "pw", "bob", "abc.def", "hunter3", "t1", "k1", "p2"]
            .iter()
            .enumerate()
        {
            assert!(!r.contains(word), "word {i} was kept");
        }
        assert!(r.contains("https://[removed]@dav.example/x"), "{r}");
        assert!(r.contains("ftp://[removed]@h.example"), "{r}");
        // Only the line after a header with no value is removed.
        assert!(r.contains("after the header\n"), "{r}");
        assert_eq!(r.matches(REDACTED_LINE).count(), 6, "{r}");
    }

    #[test]
    fn ordinary_lines_are_kept_as_they_are() {
        let text = "[INFO] [Core]: authors of the core; keyboard; tokenizer off\n\
                    [INFO] loading http://example.org/info\nno newline";
        assert_eq!(redact_credentials(text), text);
    }

    #[test]
    fn a_linked_folder_or_bad_name_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(keep(&link, "session-1", "x").is_err());
        assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
        assert!(keep(dir.path(), "../session-1", "x").is_err());
        assert!(keep(dir.path(), "other", "x").is_err());
        assert!(keep(Path::new("relative"), "session-1", "x").is_err());
    }

    #[test]
    fn write_evidence_is_its_own_file_beside_the_log_and_counts_in_the_allowance() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        let log = keep(&logs, "session-00ff", "crash").unwrap();
        let ev = keep_evidence(&logs, "session-00ff", "evidence\n").unwrap();
        assert_eq!(ev, logs.join("session-00ff.write-evidence.log"));
        assert_ne!(ev, log);
        assert_eq!(fs::read_to_string(&ev).unwrap(), "evidence\n");
        assert_eq!(
            fs::metadata(&ev).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(keep_evidence(&logs, "session-00ff", "again").is_err());
        assert!(keep_evidence(&logs, "../session-1", "x").is_err());
        for i in 2..KEPT_LOGS_MAX {
            keep(&logs, &format!("session-{i:04x}"), "x").unwrap();
        }
        // 50 files now (49 logs + 1 evidence): no more of either.
        assert!(keep_evidence(&logs, "session-ffff", "x").is_err());
        assert!(keep(&logs, "session-fffe", "x").is_err());
    }
}
