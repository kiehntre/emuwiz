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

pub(crate) fn decode(text: &str) -> Option<String> {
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

/// One game in a gamelist: its `<path>` text span and its whole
/// `<game>`/`<folder>` element span (byte ranges).
#[derive(Debug, Clone, Copy)]
struct EntrySpan {
    path: (usize, usize),
    element: (usize, usize),
}

/// Each game of a gamelist: a `<path>` element directly inside a `<game>`
/// or `<folder>` of the root, found by XML tokenising, so a `<path>` inside
/// a comment, CDATA section or processing instruction is never taken for
/// one. A `<path>` holding anything but plain text and entity references is
/// left out. `None` when the text is not well-formed XML.
fn entry_spans(xml: &str) -> Option<Vec<EntrySpan>> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut stack: Vec<Vec<u8>> = Vec::new();
    // Where the open `<path>`'s text starts, and whether it is plain text.
    let mut open: Option<(usize, bool)> = None;
    // The open game element's start, and its path span once read.
    let mut element: Option<(usize, Option<(usize, usize)>)> = None;
    let mut spans = Vec::new();
    loop {
        let before = usize::try_from(reader.buffer_position()).ok()?;
        match reader.read_event().ok()? {
            Event::Start(start) => {
                if let Some((_, plain)) = &mut open {
                    *plain = false;
                }
                let name = start.name().as_ref().to_vec();
                if stack.len() == 1 && matches!(name.as_slice(), b"game" | b"folder") {
                    element = Some((before, None));
                }
                if open.is_none()
                    && name == b"path"
                    && stack.len() == 2
                    && matches!(stack[1].as_slice(), b"game" | b"folder")
                {
                    open = Some((usize::try_from(reader.buffer_position()).ok()?, true));
                }
                stack.push(name);
            }
            Event::End(end) => {
                if stack.len() == 3
                    && end.name().as_ref() == b"path"
                    && let Some((start, plain)) = open.take()
                    && plain
                    && let Some((_, path)) = &mut element
                    && path.is_none()
                {
                    *path = Some((start, before));
                }
                if stack.len() == 2
                    && let Some((start, path)) = element.take()
                    && let Some(path) = path
                {
                    let after = usize::try_from(reader.buffer_position()).ok()?;
                    spans.push(EntrySpan {
                        path,
                        element: (start, after),
                    });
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

/// The `<path>` text spans of [`entry_spans`].
fn path_spans(xml: &str) -> Option<Vec<(usize, usize)>> {
    entry_spans(xml).map(|entries| entries.iter().map(|entry| entry.path).collect())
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
    relink_gamelists_checked(es_de_root, roots, moves, running, None)
}

/// [`relink_gamelists_with`] for an Undo: `expected` holds each entry moved
/// to another system as it was written there (by the game's path there). An
/// entry is moved back only if it is still exactly that; one edited since,
/// or with no record, is left with why.
pub fn relink_gamelists_checked(
    es_de_root: &Path,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
    running: bool,
    expected: Option<&BTreeMap<PathBuf, String>>,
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
    // A game moved to another system's folder takes its entry with it;
    // every other move is followed in place.
    let (cross, same): (BTreeMap<PathBuf, PathBuf>, BTreeMap<PathBuf, PathBuf>) = moves
        .iter()
        .map(|(old, new)| (old.clone(), new.clone()))
        .partition(|(old, new)| cross_system(old, new, roots).is_some());
    let moves = &same;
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
        match replace_checked(&file, &first, &new_text, stamp) {
            Ok(backup) => {
                report.items += count;
                report.rewritten.push((file, backup));
            }
            Err(why) => report.skipped.push((file, why)),
        }
    }
    for (old, new) in &cross {
        transfer(es_de_root, roots, old, new, stamp, expected, &mut report);
    }
    report
}

/// The root, both systems and the path inside the new one, when `new` is in
/// another system folder than `old` under the same ROM folder.
pub fn cross_system(
    old: &Path,
    new: &Path,
    roots: &[PathBuf],
) -> Option<(PathBuf, String, String, PathBuf)> {
    roots.iter().find_map(|root| {
        let split = |path: &Path| {
            let rest = path.strip_prefix(root).ok()?;
            let mut parts = rest.components();
            let system = parts.next()?.as_os_str().to_str()?.to_string();
            let inside = parts.as_path().to_path_buf();
            (!inside.as_os_str().is_empty()).then_some((system, inside))
        };
        let (from, _) = split(old)?;
        let (to, inside) = split(new)?;
        (from != to).then(|| (root.clone(), from, to, inside))
    })
}

fn owned_by_me(file: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let owner = std::fs::symlink_metadata(file).map(|m| m.uid()).ok();
    // SAFETY: geteuid has no preconditions and cannot fail.
    owner == Some(unsafe { libc::geteuid() })
}

/// Replaces `file` (read as `first`) with `text`: only the user's own file,
/// a backup kept first, and only if it is unchanged since it was read.
/// Returns the backup.
fn replace_checked(file: &Path, first: &Seal, text: &str, stamp: u64) -> Result<PathBuf, String> {
    if !owned_by_me(file) {
        return Err("belongs to another user, so it was not changed".into());
    }
    let backup = keep_backup(file, &first.bytes, stamp)?;
    // Read again just before replacing: ES-DE or an editor may have
    // written it since.
    if seal(file).ok().as_ref() != Some(first) {
        return Err(format!(
            "changed while it was being updated, so it was left as it is (the earlier version is kept as {})",
            backup.display()
        ));
    }
    crate::atomic_write_text(file, text)
        .map(|()| backup)
        .map_err(|error| format!("not rewritten: {error}"))
}

/// Creates `file` with `text`, staged and renamed in without ever replacing
/// a file that appeared meanwhile.
fn create_new(file: &Path, text: &str, stamp: u64) -> Result<(), String> {
    use crate::dat::rename_apply::noclobber::rename_noreplace;
    use std::io::Write;
    let staging = file.with_file_name(format!(
        ".gamelist.xml.emuwiz-new-{}-{stamp}",
        std::process::id()
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .and_then(|mut out| {
            out.write_all(text.as_bytes())?;
            out.sync_all()
        })
        .map_err(|e| format!("not created: {e}"))?;
    rename_noreplace(&staging, file).map_err(|error| {
        let _ = std::fs::remove_file(&staging);
        format!("not created: {error}")
    })
}

/// The whole lines an element spans, so taking it out leaves no blank line.
fn element_lines(xml: &str, (start, end): (usize, usize)) -> (usize, usize) {
    let line_start = xml[..start]
        .rfind('\n')
        .map(|at| at + 1)
        .filter(|at| xml[*at..start].trim().is_empty())
        .unwrap_or(start);
    let line_end = if xml[end..].starts_with('\n') {
        end + 1
    } else {
        end
    };
    (line_start, line_end)
}

/// A game moved to another system's folder: its entry (with all its
/// metadata) is taken out of the old system's gamelist and added to the new
/// system's, with the path re-pointed. Only into a system ES-DE already has
/// a gamelist folder for; never over an entry the new gamelist already has
/// for that path. The new system's gamelist is written first, so a stop
/// part-way leaves the entry in both, never in neither. Each changed file
/// keeps a backup; a created one is listed with no backup.
fn transfer(
    es_de_root: &Path,
    roots: &[PathBuf],
    old: &Path,
    new: &Path,
    stamp: u64,
    expected: Option<&BTreeMap<PathBuf, String>>,
    report: &mut RelinkReport,
) {
    let Some((root, from, to, inside)) = cross_system(old, new, roots) else {
        return;
    };
    let gamelists = es_de_root.join("gamelists");
    let source = gamelists.join(&from).join("gamelist.xml");
    if std::fs::symlink_metadata(&source).is_err() {
        return;
    }
    let first = match seal(&source) {
        Ok(first) => first,
        Err(why) => return report.skipped.push((source, why)),
    };
    let Ok(text) = std::str::from_utf8(&first.bytes) else {
        return report.skipped.push((source, "not UTF-8 text".into()));
    };
    let Some(entries) = entry_spans(text) else {
        return report
            .skipped
            .push((source, "not well-formed XML, so it was not changed".into()));
    };
    let listed = |span: &EntrySpan| {
        decode(&text[span.path.0..span.path.1])
            .and_then(|raw| canonical_game_path(&root, &from, &raw))
            .is_some_and(|game| game == old)
    };
    let found: Vec<&EntrySpan> = entries.iter().filter(|span| listed(span)).collect();
    let entry = match found.as_slice() {
        [] => return,
        [one] => **one,
        _ => {
            return report.skipped.push((
                source,
                format!(
                    "lists {} more than once, so its entry was left in {from}",
                    old.display()
                ),
            ));
        }
    };
    if let Some(expected) = expected {
        let current = &text[entry.element.0..entry.element.1];
        if expected.get(old).map(String::as_str) != Some(current) {
            return report.skipped.push((
                source,
                format!(
                    "the entry for {} was changed since EmuWiz moved it (or EmuWiz did not move it), so it was left in {from}",
                    old.display()
                ),
            ));
        }
    }
    let destination_folder = gamelists.join(&to);
    if !destination_folder.is_dir() {
        return report.skipped.push((
            source,
            format!(
                "ES-DE has no {to} system yet, so the entry for {} was left in {from}",
                old.display()
            ),
        ));
    }
    let destination = destination_folder.join("gamelist.xml");
    let new_path = encode(&format!("./{}", inside.to_string_lossy()));
    let moved_element = format!(
        "{}{}{}",
        &text[entry.element.0..entry.path.0],
        new_path,
        &text[entry.path.1..entry.element.1]
    );
    let (cut_start, cut_end) = element_lines(text, entry.element);
    let new_source = format!("{}{}", &text[..cut_start], &text[cut_end..]);
    // The new system's gamelist, as it is now (None: there is none yet).
    let existing = match std::fs::symlink_metadata(&destination) {
        Err(_) => None,
        Ok(_) => match seal(&destination) {
            Ok(sealed) => Some(sealed),
            Err(why) => return report.skipped.push((destination, why)),
        },
    };
    let new_destination = match &existing {
        None => format!("<?xml version=\"1.0\"?>\n<gameList>\n\t{moved_element}\n</gameList>\n"),
        Some(sealed) => {
            let Ok(current) = std::str::from_utf8(&sealed.bytes) else {
                return report.skipped.push((destination, "not UTF-8 text".into()));
            };
            let Some(spans) = entry_spans(current) else {
                return report.skipped.push((
                    destination,
                    "not well-formed XML, so it was not changed".into(),
                ));
            };
            let taken = spans.iter().any(|span| {
                decode(&current[span.path.0..span.path.1])
                    .and_then(|raw| canonical_game_path(&root, &to, &raw))
                    .is_some_and(|game| game == new)
            });
            if taken {
                return report.skipped.push((
                    destination,
                    format!(
                        "already lists {}, so its entry and metadata were kept and the old entry was left in {from}",
                        new.display()
                    ),
                ));
            }
            let Some(close) = current.rfind("</gameList>") else {
                return report.skipped.push((
                    destination,
                    "has no </gameList>, so it was not changed".into(),
                ));
            };
            let head = current[..close].trim_end_matches([' ', '\t']);
            let newline = if head.ends_with('\n') { "" } else { "\n" };
            format!("{head}{newline}\t{moved_element}\n{}", &current[close..])
        }
    };
    if !well_formed(&new_source) || !well_formed(&new_destination) {
        return report.skipped.push((
            source,
            "the moved entry would not leave well-formed XML, so nothing was changed".into(),
        ));
    }
    // The new system first: a stop now leaves the entry in both, never lost.
    match &existing {
        None => {
            if let Err(why) = create_new(&destination, &new_destination, stamp) {
                return report.skipped.push((destination, why));
            }
            report.rewritten.push((destination, PathBuf::new()));
        }
        Some(sealed) => match replace_checked(&destination, sealed, &new_destination, stamp) {
            Ok(backup) => report.rewritten.push((destination, backup)),
            Err(why) => return report.skipped.push((destination, why)),
        },
    }
    match replace_checked(&source, &first, &new_source, stamp) {
        Ok(backup) => {
            report.items += 1;
            report.rewritten.push((source, backup));
            report
                .moved_entries
                .push((new.to_path_buf(), moved_element.clone()));
        }
        Err(why) => report.skipped.push((
            source,
            format!("{why}; the entry is now in both {from} and {to}"),
        )),
    }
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
            "{} ES-DE gamelist entr{} updated (a backup of each gamelist is kept).",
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
