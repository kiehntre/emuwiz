//! The version of a game the user chose, remembered across restarts.
//!
//! Its own versioned file, written atomically under a lock, with the previous
//! file kept as a backup each time. Unknown fields are written back unchanged.
//! A file from a newer EmuWiz is read but never written; a file that cannot
//! be read is never replaced.
//!
//! The same file also keeps how the user grouped one game across systems
//! ([`super::systems`]) under its own key, `system_groups`.
//!
//! A choice applies only while it names exactly one edition whose content is
//! unchanged and which still belongs to the same game. Otherwise the
//! automatic choice is used and the saved choice is kept and reported. It is
//! never moved to another game or edition because the names look alike.

use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::{EditionIndex, Work, WorkRef};

const FORMAT: &str = "emuwiz-edition-preferences";
const VERSION: u64 = 1;
const FILE: &str = "edition_preferences.json";
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const BACKUPS_KEPT: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EditionRef {
    /// The catalogue's name for it, for display and to notice a rename.
    pub name: String,
    /// What its files must still contain.
    pub content: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Pin {
    pub id: String,
    pub work: WorkRef,
    pub edition: EditionRef,
    #[serde(default)]
    pub created_at: String,
}

/// A saved choice that does not apply now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinProblem {
    pub pin: Pin,
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Saved {
    pub pins: Vec<Pin>,
    /// Games grouped across systems, and what the user decided about them.
    pub systems: super::systems::Decisions,
    /// Made by a newer EmuWiz: choices are read, changes are refused.
    pub read_only: bool,
}

pub fn default_path() -> Result<PathBuf, String> {
    crate::app_dirs::config_path(FILE).map_err(|error| error.to_string())
}

/// The reference to save for an edition, or why it cannot be saved.
pub fn pin_for(work: &Work, edition: usize) -> Result<(WorkRef, EditionRef), &'static str> {
    let Some(work_ref) = work.work_ref.clone() else {
        return Err("Suggested groups are based on names only, so choices in them are not saved.");
    };
    let edition = &work.editions[edition];
    if edition.content.is_empty() {
        return Err("EmuWiz has no content check for this version, so the choice cannot be saved.");
    }
    Ok((
        work_ref,
        EditionRef {
            name: edition.name.clone(),
            content: edition.content.clone(),
        },
    ))
}

/// Applies saved choices to an index. Never changes a saved choice.
pub fn apply_pins(index: &mut EditionIndex, pins: &[Pin]) {
    index.pin_problems.clear();
    index.renamed_pins.clear();
    let mut by_content: std::collections::HashMap<&str, Vec<(usize, usize)>> = Default::default();
    for (at, work) in index.works.iter().enumerate() {
        if work.work_ref.is_none() {
            continue;
        }
        for (edition, details) in work.editions.iter().enumerate() {
            for content in &details.content {
                by_content.entry(content).or_default().push((at, edition));
            }
        }
    }
    let mut chosen: Vec<(usize, usize, &Pin)> = Vec::new();
    let mut problems = Vec::new();
    let mut renamed = Vec::new();
    for pin in pins {
        let mut problem = |reason| {
            problems.push(PinProblem {
                pin: pin.clone(),
                reason,
            });
        };
        let Some(first) = pin.edition.content.first() else {
            problem("The saved choice has no content check.");
            continue;
        };
        // Every remembered file must still be there, in one edition.
        let mut matching: Vec<(usize, usize)> =
            by_content.get(first.as_str()).cloned().unwrap_or_default();
        matching.retain(|(at, edition)| {
            let content = &index.works[*at].editions[*edition].content;
            pin.edition
                .content
                .iter()
                .all(|wanted| content.contains(wanted))
        });
        match matching.as_slice() {
            // Nothing else to choose from now; the choice is kept.
            [] if pin
                .edition
                .content
                .iter()
                .all(|wanted| index.single_content.contains(wanted)) => {}
            [] => problem(no_match_reason(index, pin)),
            [(at, edition)] => {
                let work = &index.works[*at];
                if !work
                    .work_ref
                    .as_ref()
                    .is_some_and(|work| work.same_work(&pin.work))
                {
                    problem("The catalogue now groups this version with a different game.");
                    continue;
                }
                let now = &work.editions[*edition];
                if now.playability == crate::playing_library::one_per_game::Playability::Unavailable
                {
                    problem("This version's files are not available.");
                    continue;
                }
                if pins
                    .iter()
                    .any(|other| other.id != pin.id && other.work.same_work(&pin.work))
                {
                    problem("More than one choice is saved for this game.");
                    continue;
                }
                if now.name != pin.edition.name {
                    renamed.push(format!("{} is now called {}", pin.edition.name, now.name));
                }
                chosen.push((*at, *edition, pin));
            }
            _ => problem("Two versions in your library match this choice."),
        }
    }
    let chosen: Vec<(usize, usize)> = chosen
        .into_iter()
        .map(|(at, edition, _)| (at, edition))
        .collect();
    for work in &mut index.works {
        work.chosen = None;
    }
    for (at, edition) in chosen {
        index.works[at].chosen = Some(edition);
    }
    index.pin_problems = problems;
    index.renamed_pins = renamed;
}

fn no_match_reason(index: &EditionIndex, pin: &Pin) -> &'static str {
    let same_name = index.works.iter().any(|work| {
        work.work_ref
            .as_ref()
            .is_some_and(|work| work.same_work(&pin.work))
            && work
                .editions
                .iter()
                .any(|edition| edition.name == pin.edition.name)
    });
    if same_name {
        "The file has changed, or part of this version is missing."
    } else {
        "This version is not in your library as a verified edition of this game."
    }
}

struct Document {
    root: Map<String, Value>,
    read_only: bool,
    bytes: Vec<u8>,
}

/// `None` when nothing has been saved yet.
fn read(path: &Path) -> Result<Option<Document>, String> {
    let file = match crate::launch::process_spawn::open_regular_file_nonblocking(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("{} is too large", path.display()));
    }
    let invalid = |why: &str| format!("{} is not valid: {why}", path.display());
    let root = match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(root)) => root,
        Ok(_) => return Err(invalid("not an object")),
        Err(error) => return Err(invalid(&error.to_string())),
    };
    if root.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(invalid("not an edition preferences file"));
    }
    let version = root
        .get("version")
        .and_then(Value::as_u64)
        .filter(|version| *version > 0)
        .ok_or_else(|| invalid("no version"))?;
    Ok(Some(Document {
        root,
        read_only: version > VERSION,
        bytes,
    }))
}

fn pins(document: &Document, path: &Path) -> Result<Vec<Pin>, String> {
    let Some(values) = document.root.get("pins") else {
        return Ok(Vec::new());
    };
    let invalid = || format!("{} is not valid: unreadable choice", path.display());
    values
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|value| serde_json::from_value(value.clone()).map_err(|_| invalid()))
        .collect()
}

const SYSTEMS_KEY: &str = "system_groups";

fn systems(document: &Document, path: &Path) -> Result<super::systems::Decisions, String> {
    let Some(value) = document.root.get(SYSTEMS_KEY) else {
        return Ok(Default::default());
    };
    serde_json::from_value(value.clone())
        .map_err(|_| format!("{} is not valid: unreadable game groups", path.display()))
}

pub fn load_at(path: &Path) -> Result<Saved, String> {
    let Some(document) = read(path)? else {
        return Ok(Saved::default());
    };
    // A newer format may hold choices this build cannot read.
    let pins = match pins(&document, path) {
        Ok(pins) => pins,
        Err(_) if document.read_only => Vec::new(),
        Err(error) => return Err(error),
    };
    let systems = match systems(&document, path) {
        Ok(systems) => systems,
        Err(_) if document.read_only => Default::default(),
        Err(error) => return Err(error),
    };
    Ok(Saved {
        pins,
        systems,
        read_only: document.read_only,
    })
}

/// Changes how games are grouped across systems, under the same lock, with
/// the same backup, as every other saved choice. `apply` gets the saved
/// decisions (unknown fields kept) and the change's generation, for ids.
pub fn change_systems_at(
    path: &Path,
    apply: impl FnOnce(&mut super::systems::Decisions, u64) -> Result<(), String>,
) -> Result<Saved, String> {
    change_root(path, |root, generation| {
        let mut decisions: super::systems::Decisions = match root.get(SYSTEMS_KEY) {
            Some(value) => serde_json::from_value(value.clone())
                .map_err(|_| "Your saved game groups cannot be read, so they are not changed.")?,
            None => Default::default(),
        };
        let before = decisions.clone();
        apply(&mut decisions, generation)?;
        if decisions == before {
            return Ok(());
        }
        root.insert(
            SYSTEMS_KEY.into(),
            serde_json::to_value(&decisions).map_err(|error| error.to_string())?,
        );
        Ok(())
    })
}

/// Remembers a choice, replacing only the choice for the same game.
pub fn set_at(path: &Path, work: &WorkRef, edition: &EditionRef) -> Result<Saved, String> {
    change(path, |list, generation| {
        // The stored value, so fields this build does not know survive.
        list.retain(|value| !is_for(value, work));
        let pin = Pin {
            id: format!("pin-{generation}"),
            work: work.clone(),
            edition: edition.clone(),
            created_at: crate::database::now_utc_string(),
        };
        list.push(serde_json::to_value(pin).map_err(|error| error.to_string())?);
        Ok(())
    })
}

/// Forgets the choice for exactly this game.
pub fn clear_at(path: &Path, work: &WorkRef) -> Result<Saved, String> {
    change(path, |list, _| {
        list.retain(|value| !is_for(value, work));
        Ok(())
    })
}

fn is_for(value: &Value, work: &WorkRef) -> bool {
    value
        .get("work")
        .and_then(|value| serde_json::from_value::<WorkRef>(value.clone()).ok())
        .is_some_and(|saved| saved.same_work(work))
}

fn change(
    path: &Path,
    apply: impl FnOnce(&mut Vec<Value>, u64) -> Result<(), String>,
) -> Result<Saved, String> {
    change_root(path, |root, generation| {
        let mut list = root
            .get("pins")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        apply(&mut list, generation)?;
        root.insert("pins".into(), Value::Array(list));
        Ok(())
    })
}

/// Applies `apply` to the saved file as it is now, under the lock, keeping
/// the previous file as a backup. Writes nothing when nothing changed.
fn change_root(
    path: &Path,
    apply: impl FnOnce(&mut Map<String, Value>, u64) -> Result<(), String>,
) -> Result<Saved, String> {
    let text = |error: std::io::Error| format!("{}: {error}", path.display());
    let parent = path.parent().ok_or("no settings folder")?;
    std::fs::create_dir_all(parent).map_err(text)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path.with_extension("lock"))
        .map_err(text)?;
    // SAFETY: the descriptor is open for the whole call.
    let locked = || unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    // A process started at that moment holds a copy of the lock until it
    // executes, so one failure is not another window.
    let mut tries = 0;
    while !locked() && tries < 50 {
        tries += 1;
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if tries == 50 {
        return Err("Another EmuWiz window is saving a choice. Try again.".into());
    }
    // Always applied to the file as it is now, never to an earlier read.
    let document = read(path)?;
    if document.as_ref().is_some_and(|document| document.read_only) {
        return Err(
            "Your saved choices were made by a newer EmuWiz, so they cannot be changed here."
                .into(),
        );
    }
    let mut root = match &document {
        Some(document) => {
            pins(document, path)?;
            systems(document, path)?;
            document.root.clone()
        }
        None => Map::new(),
    };
    let generation = root
        .get("generation")
        .and_then(Value::as_u64)
        .unwrap_or_default()
        .checked_add(1)
        .ok_or("too many changes")?;
    let before = root.clone();
    apply(&mut root, generation)?;
    // An empty list where there was none is no change either.
    let empty = |key: &str, root: &Map<String, Value>| {
        root.get(key)
            .is_none_or(|value| value.as_array().is_some_and(Vec::is_empty))
    };
    let unchanged = root.iter().all(|(key, value)| {
        before.get(key) == Some(value)
            || (key == "pins" && empty(key, &before) && empty(key, &root))
    }) && before.keys().all(|key| root.contains_key(key));
    if unchanged {
        return load_at(path);
    }
    root.insert("format".into(), json!(FORMAT));
    root.insert("version".into(), json!(VERSION));
    root.insert("generation".into(), json!(generation));
    root.insert(
        "written_by".into(),
        json!(concat!("emuwiz ", env!("CARGO_PKG_VERSION"))),
    );
    root.insert(
        "written_at".into(),
        json!(crate::database::now_utc_string()),
    );
    let mut contents =
        serde_json::to_string_pretty(&Value::Object(root)).map_err(|error| error.to_string())?;
    contents.push('\n');
    if contents.len() as u64 > MAX_FILE_BYTES {
        return Err("Too many saved choices; reset some first.".into());
    }
    if let Some(document) = &document {
        back_up(path, &document.bytes, generation - 1)?;
    }
    replace(path, contents.as_bytes()).map_err(text)?;
    load_at(path)
}

/// Replaces the file, never readable by anyone else at any moment.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut temporary = tempfile_in(parent)?;
    let written = temporary
        .1
        .write_all(bytes)
        .and_then(|()| temporary.1.sync_all())
        .and_then(|()| std::fs::rename(&temporary.0, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary.0);
    }
    written?;
    std::fs::File::open(parent)?.sync_all()
}

/// A new, empty, private file. Only called while the lock is held.
fn tempfile_in(folder: &Path) -> std::io::Result<(std::path::PathBuf, std::fs::File)> {
    for attempt in 0..100 {
        let path = folder.join(format!(".editions-{}-{attempt}.tmp", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// Keeps the replaced file. Only files this function names are pruned.
fn back_up(path: &Path, bytes: &[u8], generation: u64) -> Result<(), String> {
    use std::io::Write;
    let text = |error: std::io::Error| format!("backup of {}: {error}", path.display());
    let folder = path.with_extension("backups");
    match std::fs::DirBuilder::new().create(&folder) {
        Ok(()) => std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))
            .map_err(text)?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(text(error)),
    }
    if !std::fs::symlink_metadata(&folder).map_err(text)?.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    let name = format!(
        "{generation:08}-{}.json",
        crate::database::now_utc_string().replace(':', "")
    );
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(folder.join(name))
    {
        Ok(mut file) => file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(text)?,
        Err(error) => return Err(text(error)),
    }
    let mut names: Vec<String> = std::fs::read_dir(&folder)
        .map_err(text)?
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            name.len() > 13
                && name.as_bytes()[..8].iter().all(u8::is_ascii_digit)
                && name.as_bytes()[8] == b'-'
                && name.ends_with("Z.json")
        })
        .collect();
    // By when they were made: a restored file can have a lower generation.
    names.sort_by(|left, right| (&left[9..], left).cmp(&(&right[9..], right)));
    for old in &names[..names.len().saturating_sub(BACKUPS_KEPT)] {
        let _ = std::fs::remove_file(folder.join(old));
    }
    Ok(())
}
