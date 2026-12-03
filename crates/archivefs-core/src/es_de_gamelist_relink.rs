//! Re-points ES-DE gamelist entries at games that EmuWiz moved, the ES-DE
//! twin of [`crate::retroarch_playlist_relink`].
//!
//! An ES-DE gamelist (`<ES-DE>/gamelists/<system>/gamelist.xml`) names each
//! game by a `<path>` relative to `<ROM folder>/<system>/` (`./Game.zip`).
//! Only the text of a `<path>` whose game moved changes; every other byte of
//! the file stays as it was (nothing is parsed and written back). A game that
//! left its system's ROM folder is not re-pointed, and neither is one whose
//! new name the gamelist already lists: both are reported.
//!
//! Before a file changes, a copy is kept beside it
//! (`gamelist.xml.emuwiz-before-<unix>`, staged and then renamed into place
//! without ever replacing a file). The file is read again just before it is
//! replaced, and left alone if it changed. Nothing is written while ES-DE may
//! be running, because it writes its gamelists on exit; when that cannot be
//! told, nothing is written either.
//!
//! ES-DE's downloaded covers, screenshots and videos are named after the game
//! file and are not renamed: that is ES-DE's own data. The outcome says so.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::emulator_environment::es_de_metadata::{
    MAX_SYSTEM_DIRECTORIES, canonical_game_path, configured_rom_directory, read_bounded_gamelist,
};
use crate::retroarch_playlist_relink::RelinkReport;

/// ES-DE's folder under `home` (gamelists, settings, downloaded media).
pub fn es_de_root(home: &Path) -> PathBuf {
    home.join("ES-DE")
}

/// The ROM folder ES-DE resolves gamelist paths against: its own
/// `ROMDirectory` setting, else `~/ROMs`, as written and as it resolves.
pub fn rom_roots(home: &Path) -> Vec<PathBuf> {
    let root = configured_rom_directory(&es_de_root(home)).unwrap_or_else(|| home.join("ROMs"));
    let mut roots = vec![root.clone()];
    if let Ok(resolved) = std::fs::canonicalize(&root)
        && resolved != root
    {
        roots.push(resolved);
    }
    roots
}

/// What one process looks like to the running check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    EsDe,
    NotEsDe,
    /// Cannot be told apart (an AppImage whose program is unreadable).
    Unsure,
}

fn names_es_de(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("es-de") || text.contains("emulationstation")
}

/// Whether a process with this `comm`, executable path and command line is
/// ES-DE. ES-DE's AppImage often shows as `AppRun`: then the executable path
/// or command line decides, and when neither is readable it is `Unsure`.
pub fn classify(comm: &str, exe: Option<&str>, cmdline: Option<&str>) -> Seen {
    if names_es_de(comm) || exe.is_some_and(names_es_de) || cmdline.is_some_and(names_es_de) {
        return Seen::EsDe;
    }
    let apprun = comm.trim().eq_ignore_ascii_case("AppRun");
    if apprun && exe.is_none() && cmdline.is_none_or(str::is_empty) {
        return Seen::Unsure;
    }
    Seen::NotEsDe
}

/// Whether ES-DE may be running: any process that is ES-DE, or that cannot
/// be told apart from it (read-only `/proc` scan).
pub fn es_de_may_be_running() -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let dir = entry.path();
        let Ok(comm) = std::fs::read_to_string(dir.join("comm")) else {
            return false;
        };
        let exe = std::fs::read_link(dir.join("exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let cmdline = std::fs::read(dir.join("cmdline"))
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " "));
        classify(comm.trim(), exe.as_deref(), cmdline.as_deref()) != Seen::NotEsDe
    })
}

fn decode(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let end = rest[at..].find(';')? + at;
        let entity = &rest[at + 1..end];
        let ch = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) = entity.strip_prefix("#x") {
                    u32::from_str_radix(hex, 16).ok()?
                } else {
                    entity.strip_prefix('#')?.parse().ok()?
                };
                char::from_u32(code)?
            }
        };
        out.push(ch);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

fn encode(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The text span (byte range) of each game's `<path>`: a `<path>` element
/// directly inside a `<game>` or `<folder>` of the root, found by XML
/// tokenising, so a `<path>` inside a comment, CDATA section or processing
/// instruction is never taken for one. A `<path>` holding anything but
/// plain text and entity references is left out. `None` when the text is
/// not well-formed XML.
fn path_spans(xml: &str) -> Option<Vec<(usize, usize)>> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut stack: Vec<Vec<u8>> = Vec::new();
    // Where the open `<path>`'s text starts, and whether it is plain text.
    let mut open: Option<(usize, bool)> = None;
    let mut spans = Vec::new();
    loop {
        let before = usize::try_from(reader.buffer_position()).ok()?;
        match reader.read_event().ok()? {
            Event::Start(element) => {
                if let Some((_, plain)) = &mut open {
                    *plain = false;
                }
                let name = element.name().as_ref().to_vec();
                if open.is_none()
                    && name == b"path"
                    && stack.len() == 2
                    && matches!(stack[1].as_slice(), b"game" | b"folder")
                {
                    open = Some((usize::try_from(reader.buffer_position()).ok()?, true));
                }
                stack.push(name);
            }
            Event::End(element) => {
                if stack.len() == 3
                    && element.name().as_ref() == b"path"
                    && let Some((start, plain)) = open.take()
                    && plain
                {
                    spans.push((start, before));
                }
                stack.pop();
            }
            Event::Empty(_) | Event::CData(_) | Event::Comment(_) | Event::PI(_) => {
                if let Some((_, plain)) = &mut open {
                    *plain = false;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    stack.is_empty().then_some(spans)
}

/// Whether `xml` is well-formed (read to the end without an error).
fn well_formed(xml: &str) -> bool {
    path_spans(xml).is_some()
}

/// The new path for `game` if it, or the game folder it sits in, moved.
fn moved_to(game: &Path, moves: &BTreeMap<PathBuf, PathBuf>) -> Option<PathBuf> {
    let old = game.ancestors().find(|a| moves.contains_key(*a))?;
    let new = moves.get(old)?;
    let rest = game.strip_prefix(old).ok()?;
    Some(if rest.as_os_str().is_empty() {
        new.clone()
    } else {
        new.join(rest)
    })
}

/// One gamelist's new text: `Ok(None)` when no entry refers to a moved game.
/// Returns the text, the entries re-pointed and why any were left as they
/// were. `Err` when the gamelist, or the text it would become, is not
/// well-formed XML.
pub fn relink_text(
    xml: &str,
    system: &str,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Result<Option<(String, usize, Vec<String>)>, String> {
    let spans = path_spans(xml).ok_or("not well-formed XML, so it was not changed")?;
    // Every game the gamelist names, under each form of the ROM folder.
    let listed: BTreeSet<PathBuf> = spans
        .iter()
        .filter_map(|&(start, end)| decode(&xml[start..end]))
        .flat_map(|raw| {
            roots
                .iter()
                .filter_map(|root| canonical_game_path(root, system, &raw))
                .collect::<Vec<_>>()
        })
        .collect();
    let mut out = String::with_capacity(xml.len());
    let mut last = 0;
    let mut changed = 0;
    let mut left = Vec::new();
    let mut touched = false;
    for &(start, end) in &spans {
        let Some(raw) = decode(&xml[start..end]) else {
            continue;
        };
        // The entry's game under a form of the ROM folder, and where it went.
        let Some((game, root, new)) = roots.iter().find_map(|root| {
            let game = canonical_game_path(root, system, &raw)?;
            let new = moved_to(&game, moves)?;
            Some((game, root, new))
        }) else {
            continue;
        };
        touched = true;
        let Some(relative) = new
            .strip_prefix(root.join(system))
            .ok()
            .filter(|rest| !rest.as_os_str().is_empty())
        else {
            left.push(format!(
                "{} moved out of the {system} ROM folder, so its entry was left as it was",
                game.display()
            ));
            continue;
        };
        if roots
            .iter()
            .any(|r| listed.contains(&r.join(system).join(relative)))
        {
            left.push(format!(
                "{} is already listed under its new name, so the old entry was left as it was",
                game.display()
            ));
            continue;
        }
        out.push_str(&xml[last..start]);
        out.push_str(&encode(&format!("./{}", relative.to_string_lossy())));
        last = end;
        changed += 1;
    }
    if !touched {
        return Ok(None);
    }
    out.push_str(&xml[last..]);
    if !well_formed(&out) {
        return Err("the updated text would not be well-formed XML, so it was not changed".into());
    }
    Ok(Some((out, changed, left)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Seal {
    bytes: Vec<u8>,
    dev: u64,
    ino: u64,
}

fn seal(path: &Path) -> Result<Seal, String> {
    use std::os::unix::fs::MetadataExt;
    let bytes = read_bounded_gamelist(path)?;
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    Ok(Seal {
        bytes,
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

/// Keeps `bytes` beside `file` as `<name>.emuwiz-before-<stamp>[-n]`: staged
/// in a file of its own, then renamed into place without ever replacing one.
/// Only that staging file is ever removed, never a backup.
fn keep_backup(file: &Path, bytes: &[u8], stamp: u64) -> Result<PathBuf, String> {
    use crate::dat::rename_apply::noclobber::{NoClobberError, rename_noreplace};
    use std::io::Write;
    let name = file
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let staging = file.with_file_name(format!(
        ".{name}.emuwiz-staging-{}-{stamp}",
        std::process::id()
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .and_then(|mut out| {
            out.write_all(bytes)?;
            out.sync_all()
        })
        .map_err(|e| format!("could not keep a backup: {e}"))?;
    for attempt in 0..100 {
        let backup = if attempt == 0 {
            file.with_file_name(format!("{name}.emuwiz-before-{stamp}"))
        } else {
            file.with_file_name(format!("{name}.emuwiz-before-{stamp}-{attempt}"))
        };
        match rename_noreplace(&staging, &backup) {
            Ok(()) => return Ok(backup),
            Err(NoClobberError::DestinationExists) => continue,
            Err(error) => {
                let _ = std::fs::remove_file(&staging);
                return Err(format!("could not keep a backup: {error}"));
            }
        }
    }
    let _ = std::fs::remove_file(&staging);
    Err("could not keep a backup: no free backup name".into())
}

/// Re-points the gamelists under `es_de_root` at the moved games, unless
/// ES-DE may be running.
pub fn relink_gamelists(
    es_de_root: &Path,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> RelinkReport {
    relink_gamelists_with(es_de_root, roots, moves, es_de_may_be_running())
}

pub fn relink_gamelists_with(
    es_de_root: &Path,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
    running: bool,
) -> RelinkReport {
    let mut report = RelinkReport::default();
    if moves.is_empty() {
        return report;
    }
    let Ok(entries) = std::fs::read_dir(es_de_root.join("gamelists")) else {
        return report;
    };
    if running {
        report.retroarch_running = true;
        return report;
    }
    let stamp = crate::dat::sources::now_unix();
    let mut systems: Vec<_> = entries.flatten().collect();
    systems.sort_by_key(|entry| entry.file_name());
    for directory in systems.into_iter().take(MAX_SYSTEM_DIRECTORIES) {
        if !directory.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let system = directory.file_name().to_string_lossy().into_owned();
        let file = directory.path().join("gamelist.xml");
        if std::fs::symlink_metadata(&file).is_err() {
            continue;
        }
        let first = match seal(&file) {
            Ok(first) => first,
            Err(why) => {
                report.skipped.push((file, why));
                continue;
            }
        };
        let Ok(text) = std::str::from_utf8(&first.bytes) else {
            report.skipped.push((file, "not UTF-8 text".into()));
            continue;
        };
        let (new_text, count, left) = match relink_text(text, &system, roots, moves) {
            Ok(Some(found)) => found,
            Ok(None) => continue,
            Err(why) => {
                // Only worth reporting when the file mentions a moved game.
                if moves.keys().any(|old| {
                    old.file_name()
                        .is_some_and(|name| text.contains(&*name.to_string_lossy()))
                }) {
                    report.skipped.push((file, why));
                }
                continue;
            }
        };
        for why in left {
            report.skipped.push((file.clone(), why));
        }
        if count == 0 {
            continue;
        }
        {
            use std::os::unix::fs::MetadataExt;
            let owner = std::fs::symlink_metadata(&file).map(|m| m.uid()).ok();
            // SAFETY: geteuid has no preconditions and cannot fail.
            if owner != Some(unsafe { libc::geteuid() }) {
                report.skipped.push((
                    file,
                    "belongs to another user, so it was not changed".into(),
                ));
                continue;
            }
        }
        let backup = match keep_backup(&file, &first.bytes, stamp) {
            Ok(backup) => backup,
            Err(why) => {
                report.skipped.push((file, why));
                continue;
            }
        };
        // Read again just before replacing: ES-DE or an editor may have
        // written it since.
        if seal(&file).ok().as_ref() != Some(&first) {
            report.skipped.push((
                file,
                format!(
                    "changed while it was being updated, so it was left as it is (the earlier version is kept as {})",
                    backup.display()
                ),
            ));
            continue;
        }
        match crate::atomic_write_text(&file, &new_text) {
            Ok(()) => {
                report.items += count;
                report.rewritten.push((file, backup));
            }
            Err(error) => report
                .skipped
                .push((file, format!("not rewritten: {error}"))),
        }
    }
    report
}

/// One line for an outcome message, or `None` when no gamelist was involved.
pub fn summary_line(report: &RelinkReport) -> Option<String> {
    if report.retroarch_running {
        return Some(
            "ES-DE may be open, so its gamelists were not updated: they still list the previous file name."
                .into(),
        );
    }
    let mut parts = Vec::new();
    if report.items > 0 {
        parts.push(format!(
            "{} ES-DE gamelist entr{} updated (a backup of each gamelist is kept); ES-DE covers and screenshots keep the previous file name.",
            report.items,
            if report.items == 1 { "y" } else { "ies" }
        ));
    }
    if !report.skipped.is_empty() {
        parts.push(format!(
            "{} ES-DE gamelist change{} left out: {}.",
            report.skipped.len(),
            if report.skipped.len() == 1 { "" } else { "s" },
            report
                .skipped
                .iter()
                .map(|(file, why)| format!("{} ({why})", file.display()))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

#[cfg(test)]
#[path = "es_de_gamelist_relink_tests.rs"]
mod tests;
