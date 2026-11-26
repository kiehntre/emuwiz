//! Controller profiles for a finder session (owner, G4 2026-11-26).
//!
//! The session's RetroArch runs with a scratch `HOME`, so on its own it finds
//! no controller autoconfiguration and a controller does nothing. Real
//! profiles may also bind RetroArch actions to controller buttons (for
//! example Guide = menu), and RetroArch uses a profile's button whenever the
//! session's own bind is `nul`, so unbinding hotkeys in the generated config
//! is not enough. The finder therefore copies the user's profiles into
//! scratch, keeping only device identity and game-button lines: every other
//! key, every RetroArch action among them, is dropped. The originals are only
//! read: opened without following links, never written.

use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Game buttons and sticks a profile may map (the RetroPad).
const GAME_BUTTONS: [&str; 24] = [
    "b",
    "y",
    "select",
    "start",
    "up",
    "down",
    "left",
    "right",
    "a",
    "x",
    "l",
    "r",
    "l2",
    "r2",
    "l3",
    "r3",
    "l_x_plus",
    "l_x_minus",
    "l_y_plus",
    "l_y_minus",
    "r_x_plus",
    "r_x_minus",
    "r_y_plus",
    "r_y_minus",
];

/// Keys that name the device a profile is for.
const IDENTITY_KEYS: [&str; 5] = [
    "input_driver",
    "input_device",
    "input_device_display_name",
    "input_vendor_id",
    "input_product_id",
];

/// Bounds on what is copied.
pub const PROFILE_FILE_LIMIT: u64 = 1024 * 1024;
pub const PROFILE_TOTAL_LIMIT: u64 = 16 * 1024 * 1024;
pub const PROFILE_COUNT_LIMIT: usize = 4096;
const PROFILE_DEPTH_LIMIT: usize = 3;

/// True only for a key the filtered profile keeps.
pub fn is_kept_profile_key(key: &str) -> bool {
    if IDENTITY_KEYS.contains(&key) {
        return true;
    }
    if let Some((base, n)) = key.rsplit_once("_alt")
        && IDENTITY_KEYS[1..].contains(&base)
        && n.len() == 1
        && n.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    let Some(rest) = key.strip_prefix("input_") else {
        return false;
    };
    let rest = rest.strip_suffix("_label").unwrap_or(rest);
    let Some((button, kind)) = rest.rsplit_once('_') else {
        return false;
    };
    matches!(kind, "btn" | "axis") && GAME_BUTTONS.contains(&button)
}

/// A value kept only when it is a quoted string (anything but quotes and
/// control characters inside, e.g. "Retrode Mega Drive #1"; only a `#`
/// comment may follow the closing quote) or a bare token without spaces,
/// quotes or comment marks. The line is rewritten, so nothing else survives.
fn plain_value(value: &str) -> Option<&str> {
    let v = value.trim();
    let inner = match v.strip_prefix('"') {
        Some(rest) => {
            let (inner, after) = rest.split_once('"')?;
            let after = after.trim_start();
            if !after.is_empty() && !after.starts_with('#') {
                return None;
            }
            inner
        }
        None if v.chars().any(|c| c == '#' || c == ' ' || c == '"') => return None,
        None => v,
    };
    (!inner.is_empty() && inner.len() <= 128 && !inner.chars().any(char::is_control))
        .then_some(inner)
}

/// The profile with only identity and game-button lines, each rewritten as
/// `key = "value"`. Returns the text and how many lines were dropped.
pub fn filter_profile(text: &str) -> (String, usize) {
    let mut out = String::new();
    let mut dropped = 0;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let kept = line.split_once('=').and_then(|(k, v)| {
            let k = k.trim();
            if is_kept_profile_key(k) {
                plain_value(v).map(|v| format!("{k} = \"{v}\"\n"))
            } else {
                None
            }
        });
        match kept {
            Some(l) => out.push_str(&l),
            None => dropped += 1,
        }
    }
    (out, dropped)
}

/// What [`copy_filtered_profiles`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProfileCopy {
    pub files: usize,
    pub dropped_lines: usize,
    /// Entries not copied: links, non-`.cfg`, too large, too deep, unreadable.
    pub skipped: usize,
}

/// Where the user's RetroArch keeps profiles: the seed's own
/// `joypad_autoconfig_dir` (absolute, or `~/` with `home` known), else
/// RetroArch's Linux default under `home`. Read from the raw seed text.
pub fn profile_source(seed: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    let home = home.filter(|h| h.is_absolute());
    let configured = seed.and_then(|s| {
        s.lines()
            .filter_map(|l| l.split_once('='))
            .filter(|(k, _)| k.trim() == "joypad_autoconfig_dir")
            .map(|(_, v)| v.trim().trim_matches('"').to_string())
            .next_back()
    });
    match configured.as_deref() {
        Some(v) if v.starts_with("~/") => home.map(|h| h.join(&v[2..])),
        Some(v) if Path::new(v).is_absolute() => Some(PathBuf::from(v)),
        _ => home.map(|h| h.join(".config/retroarch/autoconfig")),
    }
}

/// Copies every `.cfg` profile under `source` (up to three folders deep, no
/// links followed) into `dest`, filtered by [`filter_profile`], keeping the
/// folder layout. `dest` must exist and be empty. A missing `source` copies
/// nothing. Exceeding a bound stops with an error; what was copied stays.
pub fn copy_filtered_profiles(source: &Path, dest: &Path) -> Result<ProfileCopy, String> {
    let mut done = ProfileCopy::default();
    let mut total = 0u64;
    match fs::symlink_metadata(source) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(format!("{} is not a folder", source.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(done),
        Err(e) => return Err(format!("{}: {e}", source.display())),
    }
    let mut stack = vec![(source.to_path_buf(), dest.to_path_buf(), 0usize)];
    while let Some((from, to, depth)) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&from)
            .map_err(|e| format!("{}: {e}", from.display()))?
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name();
            let meta = match fs::symlink_metadata(entry.path()) {
                Ok(m) => m,
                Err(_) => {
                    done.skipped += 1;
                    continue;
                }
            };
            if meta.is_dir() {
                if depth + 1 > PROFILE_DEPTH_LIMIT {
                    done.skipped += 1;
                    continue;
                }
                let sub = to.join(&name);
                fs::create_dir(&sub).map_err(|e| format!("{}: {e}", sub.display()))?;
                stack.push((entry.path(), sub, depth + 1));
                continue;
            }
            let is_cfg = Path::new(&name).extension().is_some_and(|x| x == "cfg");
            if !meta.is_file() || !is_cfg || meta.len() > PROFILE_FILE_LIMIT {
                done.skipped += 1;
                continue;
            }
            if done.files >= PROFILE_COUNT_LIMIT {
                return Err(format!(
                    "more than {PROFILE_COUNT_LIMIT} controller profiles"
                ));
            }
            // Counted as read, not as stat says: a file may grow after stat.
            let Ok((text, read)) = read_profile(&entry.path()) else {
                done.skipped += 1;
                continue;
            };
            total += read;
            if total > PROFILE_TOTAL_LIMIT {
                return Err("controller profiles larger than 16 MiB in total".into());
            }
            let (filtered, dropped) = filter_profile(&text);
            let target = to.join(&name);
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&target)
                .and_then(|mut f| std::io::Write::write_all(&mut f, filtered.as_bytes()))
                .map_err(|e| format!("{}: {e}", target.display()))?;
            done.files += 1;
            done.dropped_lines += dropped;
        }
    }
    Ok(done)
}

/// One profile and its size as read, without following a link or waiting on
/// a pipe. More than [`PROFILE_FILE_LIMIT`] bytes is refused.
fn read_profile(path: &Path) -> std::io::Result<(String, u64)> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut bytes = Vec::new();
    file.take(PROFILE_FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > PROFILE_FILE_LIMIT {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    Ok((
        String::from_utf8_lossy(&bytes).into_owned(),
        bytes.len() as u64,
    ))
}
