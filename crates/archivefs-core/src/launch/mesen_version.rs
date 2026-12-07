//! Mesen 2 version evidence, read without running Mesen.
//!
//! # Why Mesen is never executed for its version
//!
//! Mesen 2 has no side-effect-free version option. Its `Program.Main` picks
//! the profile folder, extracts its embedded native libraries and databases
//! into it (`DependencyHelper`) and starts the Avalonia window before any
//! argument is looked at. Measured on the official Linux x64 2.1.1 build in a
//! scratch profile with no display: `Mesen --version` wrote `MesenCore.so`,
//! `libSkiaSharp.so`, `libHarfBuzzSharp.so`, `MesenNesDB.txt` and Satellaview
//! data into the profile, then aborted with `XOpenDisplay failed`. With a
//! display it would open a window. The shared explicit-action probe in
//! [`super::version_probe`] is therefore not used for Mesen.
//!
//! # What is read instead
//!
//! The official Linux build is a .NET NativeAOT executable. Its embedded
//! reflection metadata keeps the Mesen assembly's attributes as NativeFormat
//! strings (a one-byte `2 × length` prefix, then the UTF-8 text), in this
//! order: the copyright (`(C) 2014-2025 Sour`), the plain version (`2.1.1`)
//! and the informational version with its source commit
//! (`2.1.1+137ae7ce…`). [`read_embedded_mesen_version`] pins the file through
//! one descriptor exactly like the probe does (no symlink, native ELF, owner
//! and mode rules, at most 128 MiB), hashes it, and in the same single pass
//! looks for exactly that sequence: a copyright naming Mesen's author, then a
//! `MAJOR.MINOR.PATCH` version, then the same version followed by `+` and a
//! 40-digit commit. Exactly one such sequence must exist; none, or two that
//! disagree, is no evidence. Nothing is executed and nothing is written.
//!
//! This is the build's own claim about itself
//! ([`VersionSource::SelfReportedEmbeddedMetadata`]), bound to the SHA-256 of
//! the bytes it was read from. It chooses the launch contract; it does not
//! prove the file is a genuine upstream build. Other build shapes (a .NET
//! single-file bundle, a future metadata layout) are simply not recognised
//! and stay blocked with that reason.
//!
//! # Where the evidence lives
//!
//! The person asks for the check explicitly. The answer is kept in a small
//! EmuWiz-owned file ([`MESEN_VERSION_STORE_FILE`] in the EmuWiz config
//! folder), never in Mesen's own profile. Readiness uses an entry only while
//! the file's metadata stamp still matches; a launch also compares the hash.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use super::version_probe::{PinnedExecutable, VersionEvidence, VersionSource};
use crate::patch_manager::MesenProfileDiscoveryRoots;

/// Leaf under the EmuWiz config directory.
pub const MESEN_VERSION_STORE_FILE: &str = "mesen_version_evidence.json";
/// The only Mesen generation the launch contract is written for.
pub const SUPPORTED_MESEN_MAJOR: u64 = 2;
const MAX_STORE_BYTES: u64 = 64 * 1024;
const MAX_STORE_ENTRIES: usize = 16;
/// Bytes kept from the previous chunk so a sequence split across chunks is
/// still seen (copyright + two versions stay far below this).
const OVERLAP: usize = 512;
const COMMIT_HEX: usize = 40;

/// Reads the version embedded in the Mesen executable at `path` without
/// running it, bound to the exact bytes read. See the module docs.
pub fn read_embedded_mesen_version(path: &Path) -> Result<VersionEvidence, String> {
    let mut scanner = Scanner::default();
    let pinned = PinnedExecutable::open_inspecting(path, |chunk| scanner.feed(chunk))?;
    let version = scanner.finish()?;
    VersionEvidence::for_pinned(
        &pinned,
        version,
        VersionSource::SelfReportedEmbeddedMetadata,
    )
    .ok_or_else(|| "the Mesen file has no usable modification time".into())
}

/// Whether a recorded version is one the Mesen launch contract supports.
pub fn is_supported(evidence: &VersionEvidence) -> bool {
    evidence.major() == Some(SUPPORTED_MESEN_MAJOR)
}

/// Streaming search for the embedded attribute sequence. Matches are keyed
/// by absolute offset so the overlap never counts one twice.
#[derive(Default)]
struct Scanner {
    window: Vec<u8>,
    /// Absolute offset of `window[0]`.
    base: u64,
    found: BTreeMap<u64, String>,
}

impl Scanner {
    fn feed(&mut self, chunk: &[u8]) {
        self.window.extend_from_slice(chunk);
        for (offset, version) in find_sequences(&self.window) {
            self.found.insert(self.base + offset as u64, version);
        }
        if self.window.len() > OVERLAP {
            let drop = self.window.len() - OVERLAP;
            self.window.drain(..drop);
            self.base += drop as u64;
        }
    }

    fn finish(self) -> Result<String, String> {
        let mut versions: Vec<String> = self.found.into_values().collect();
        versions.dedup();
        match versions.as_slice() {
            [one] => Ok(one.clone()),
            [] => Err("this program does not carry the Mesen 2 version information EmuWiz can read without running it (only the official NativeAOT Linux build layout is recognised). Mesen was not run.".into()),
            _ => Err("this program carries more than one Mesen version; EmuWiz will not guess which applies. Mesen was not run.".into()),
        }
    }
}

/// Every `(offset of the informational string's prefix byte, version)` in
/// `bytes` whose preceding NativeFormat strings are the plain version and a
/// copyright naming Mesen's author.
fn find_sequences(bytes: &[u8]) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut start = 0;
    while let Some(relative) = bytes[start..].iter().position(|&b| b == b'+') {
        let plus = start + relative;
        start = plus + 1;
        if let Some(hit) = sequence_at(bytes, plus) {
            found.push(hit);
        }
    }
    found
}

fn sequence_at(bytes: &[u8], plus: usize) -> Option<(usize, String)> {
    // `+` then exactly 40 lower-case hex digits ending the string.
    let commit = bytes.get(plus + 1..plus + 1 + COMMIT_HEX)?;
    if !commit
        .iter()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return None;
    }
    // Walk back over the version digits and dots.
    let mut version_start = plus;
    while version_start > 0 && matches!(bytes[version_start - 1], b'0'..=b'9' | b'.') {
        version_start -= 1;
    }
    let version = std::str::from_utf8(&bytes[version_start..plus]).ok()?;
    if !is_three_part_version(version) {
        return None;
    }
    let informational_length = plus + 1 + COMMIT_HEX - version_start;
    let prefix = version_start.checked_sub(1)?;
    if usize::from(bytes[prefix]) != informational_length * 2 {
        return None;
    }
    // The plain version string ends right before that prefix byte.
    let plain_start = prefix.checked_sub(version.len())?;
    if &bytes[plain_start..prefix] != version.as_bytes() {
        return None;
    }
    let plain_prefix = plain_start.checked_sub(1)?;
    if usize::from(bytes[plain_prefix]) != version.len() * 2 {
        return None;
    }
    // And the copyright string ends right before that. Its own prefix byte
    // must give its exact length.
    let copyright_end = plain_prefix;
    let copyright = (6..=63).find_map(|length| {
        let begin = copyright_end.checked_sub(length)?;
        let length_byte = begin.checked_sub(1)?;
        (usize::from(bytes[length_byte]) == length * 2)
            .then(|| std::str::from_utf8(&bytes[begin..copyright_end]).ok())
            .flatten()
    })?;
    let looks_like_mesen = (copyright.starts_with("(C)") || copyright.starts_with("Copyright"))
        && copyright.ends_with("Sour");
    looks_like_mesen.then(|| (prefix, version.to_owned()))
}

fn is_three_part_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The EmuWiz-owned store of explicit Mesen version checks.
pub fn store_path_from_environment() -> Result<PathBuf, String> {
    crate::app_dirs::config_path(MESEN_VERSION_STORE_FILE).map_err(|e| e.to_string())
}

/// Every recorded check. A missing store is empty; anything unreadable,
/// oversized or malformed is an error (never silently treated as empty).
pub fn load_version_store(path: &Path) -> Result<Vec<VersionEvidence>, String> {
    let file = match super::process_spawn::open_regular_file_nonblocking(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("the Mesen version record cannot be read: {error}")),
    };
    let mut bytes = Vec::new();
    file.take(MAX_STORE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("the Mesen version record cannot be read: {error}"))?;
    if bytes.len() as u64 > MAX_STORE_BYTES {
        return Err("the Mesen version record is too large".into());
    }
    let entries: Vec<VersionEvidence> = serde_json::from_slice(&bytes)
        .map_err(|error| format!("the Mesen version record is not valid: {error}"))?;
    Ok(entries.into_iter().take(MAX_STORE_ENTRIES).collect())
}

/// Records `evidence`, replacing any earlier check of the same path. Written
/// through a private temporary file in the same folder; refuses to replace
/// anything that is not a regular file.
pub fn record_version_evidence(path: &Path, evidence: VersionEvidence) -> Result<(), String> {
    let mut entries = load_version_store(path)?;
    entries.retain(|entry| entry.executable != evidence.executable);
    entries.insert(0, evidence);
    entries.truncate(MAX_STORE_ENTRIES);
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!("{} is not a regular file", path.display()));
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error.to_string());
        }
        _ => {}
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec_pretty(&entries).map_err(|error| error.to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    temp.write_all(&bytes).map_err(|error| error.to_string())?;
    temp.as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    temp.persist(path).map_err(|error| error.to_string())?;
    Ok(())
}

/// The recorded check for `executable` whose stamp still matches the file
/// (one `lstat`; nothing is read or run). `None` when never checked or when
/// the file changed since.
pub fn current_evidence<'a>(
    store: &'a [VersionEvidence],
    executable: &Path,
) -> Option<&'a VersionEvidence> {
    store
        .iter()
        .find(|entry| entry.executable == executable && entry.stamp_matches(executable))
}

/// Feeds still-current recorded checks into discovery, in the form
/// `parse_mesen_version` reads. Stale entries are left out, so a changed
/// file reads as unchecked.
pub fn apply_version_evidence(roots: &mut MesenProfileDiscoveryRoots, store: &[VersionEvidence]) {
    for entry in store {
        if entry.stamp_matches(&entry.executable) {
            roots
                .known_version_outputs
                .insert(entry.executable.clone(), format!("Mesen {}", entry.version));
        }
    }
}

/// Reads the version of every Mesen program discovery would bind that has no
/// current evidence (never checked, or the file changed since: an upgrade or
/// an updated Mesen), automatically and without running it. Each answer
/// joins `store` and, when `store_path` is given, the EmuWiz-owned record.
/// Returns the reason for each program that could not be read.
///
/// With `remember_failures`, a program file whose read already failed is not
/// read again until it changes (readiness is refreshed every few seconds and
/// the file may be large); the explicit button and the click-time check pass
/// `false`.
pub fn refresh_missing_evidence(
    roots: &MesenProfileDiscoveryRoots,
    store: &mut Vec<VersionEvidence>,
    store_path: Option<&Path>,
    remember_failures: bool,
) -> std::collections::BTreeMap<PathBuf, String> {
    let mut executables: Vec<PathBuf> = crate::patch_manager::discover_mesen_profiles(roots)
        .profiles
        .iter()
        .flat_map(|profile| profile.executable_candidates.iter().map(|e| e.path.clone()))
        .collect();
    executables.sort();
    executables.dedup();
    let mut failures = std::collections::BTreeMap::new();
    for executable in executables {
        if current_evidence(store, &executable).is_some() {
            continue;
        }
        let read = if remember_failures {
            remembered_read(&executable)
        } else {
            read_embedded_mesen_version(&executable)
        };
        match read {
            Ok(evidence) => {
                // A record that cannot be written (a read-only config folder)
                // does not undo the read: the evidence is used for this
                // launch or view, and the remembered read below keeps the
                // file from being hashed again on every refresh.
                if let Some(path) = store_path {
                    let _ = record_version_evidence(path, evidence.clone());
                }
                store.retain(|entry| entry.executable != executable);
                store.insert(0, evidence);
            }
            Err(reason) => {
                failures.insert(executable, reason);
            }
        }
    }
    failures
}

/// The read, at most once per program file state (path and identity stamp):
/// both answers are remembered in memory, so a failed read and a read whose
/// record could not be written never re-hash the file on each refresh.
fn remembered_read(executable: &Path) -> Result<VersionEvidence, String> {
    use super::version_probe::ExecutableStamp;
    use std::sync::{LazyLock, Mutex};
    type Reads =
        std::collections::HashMap<PathBuf, (ExecutableStamp, Result<VersionEvidence, String>)>;
    static READ: LazyLock<Mutex<Reads>> = LazyLock::new(Default::default);
    let stamp = ExecutableStamp::of_path(executable);
    if let (Some(stamp), Ok(read)) = (&stamp, READ.lock())
        && let Some((seen, result)) = read.get(executable)
        && seen == stamp
    {
        return result.clone();
    }
    let result = read_embedded_mesen_version(executable);
    if let Ok(mut read) = READ.lock() {
        match stamp {
            Some(stamp) => {
                read.insert(executable.to_owned(), (stamp, result.clone()));
            }
            None => {
                read.remove(executable);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests;
