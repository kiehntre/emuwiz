//! Where templates are kept, and which ones the person has accepted.
//!
//! One JSON file per template in EmuWiz's data folder (`save-templates/`),
//! readable and shareable as it is. Acceptances are kept beside them by
//! material digest ([`super::Template::material_digest`]): accepting covers
//! exactly the layout accepted, so any change to which saves a template fits
//! or which bytes it reads and writes needs accepting again, and renaming a
//! value does not.
//!
//! The person may also remember a template for one save file that EmuWiz
//! cannot tie to a game (`remembered.json`): the save's path, with what was
//! known about it then (emulator, profile, system, game identity if any,
//! size). That is never applied to any other file and holds however the
//! save's contents change. It stops applying, and the person is asked again
//! with the reason, when any of that known context now differs, or the
//! template is gone or no longer fits the save. It is always shown as
//! remembered and unverified.

use super::{MAX_TEMPLATE_BYTES, Template, TemplateError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const ACCEPTED: &str = "accepted.json";
const REMEMBERED: &str = "remembered.json";
/// Save files one profile can remember a template for.
const MAX_REMEMBERED: usize = 1_000;
/// More files than this in the folder are not read.
const MAX_LISTED: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for StoreError {}

impl From<TemplateError> for StoreError {
    fn from(error: TemplateError) -> Self {
        Self(error.0)
    }
}

/// A template as kept in the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// The file name without `.json`; stays the same when it is saved again.
    pub key: String,
    pub path: PathBuf,
    pub template: Template,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub templates: Vec<Stored>,
    /// Files that are not usable templates, and why.
    pub problems: Vec<String>,
    /// Templates the person chose to remember for single save files.
    pub remembered: BTreeMap<PathBuf, Remembered>,
}

/// What is known about a save file, from the existing save discovery and
/// identity (never from the template).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveContext {
    /// Empty when not known.
    #[serde(default)]
    pub emulator: String,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub system: Option<String>,
    /// The save's game as its identity names it ([`crate::save_editor::commit::game_key`]).
    #[serde(default)]
    pub game: Option<String>,
    pub size: u64,
}

impl SaveContext {
    /// How `now` differs from what was known before, in words; a detail not
    /// known on either side is not compared, but a game identity appearing
    /// is a difference.
    pub fn differences(&self, now: &SaveContext) -> Vec<String> {
        let mut changed = Vec::new();
        let differs =
            |before: &str, after: &str| !before.is_empty() && !after.is_empty() && before != after;
        if differs(&self.emulator, &now.emulator) || differs(&self.profile, &now.profile) {
            changed.push(format!(
                "it is now kept by {} ({}), not {} ({})",
                now.emulator, now.profile, self.emulator, self.profile
            ));
        }
        if let (Some(before), Some(after)) = (&self.system, &now.system)
            && before != after
        {
            changed.push(format!("its system is now {after}, not {before}"));
        }
        if now.game.is_some() && now.game != self.game {
            changed.push(format!(
                "EmuWiz now knows its game: {}",
                now.game.as_deref().unwrap_or_default()
            ));
        }
        if self.size != now.size {
            changed.push(format!("it is now {} bytes, not {}", now.size, self.size));
        }
        changed
    }
}

/// A template the person remembered for one save file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Remembered {
    /// The template's key.
    pub template: String,
    /// What was known about the save when it was remembered.
    pub context: SaveContext,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateStore {
    dir: PathBuf,
}

impl TemplateStore {
    /// The current profile's folder.
    pub fn live() -> crate::Result<Self> {
        Ok(Self::at(
            crate::app_dirs::data_dir()?.join("save-templates"),
        ))
    }

    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Every template in the folder, by name.
    pub fn list(&self) -> Listing {
        let mut listing = Listing::default();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return listing,
            Err(error) => {
                listing
                    .problems
                    .push(format!("{}: {error}", self.dir.display()));
                return listing;
            }
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension().is_some_and(|ext| ext == "json")
                    && path
                        .file_name()
                        .is_some_and(|name| name != ACCEPTED && name != REMEMBERED)
            })
            .take(MAX_LISTED)
            .collect();
        paths.sort();
        for path in paths {
            let Some(key) = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
            else {
                continue;
            };
            match read_text(&path).and_then(|text| Ok(Template::from_json(&text)?)) {
                Ok(template) => listing.templates.push(Stored {
                    key,
                    path,
                    template,
                }),
                Err(error) => listing
                    .problems
                    .push(format!("{}: {error}", path.display())),
            }
        }
        listing
            .templates
            .sort_by(|a, b| a.template.name.cmp(&b.template.name));
        listing.remembered = self.remembered_all();
        listing
    }

    /// The templates that fit `save`.
    pub fn fitting(&self, save: &[u8]) -> Vec<Stored> {
        self.list()
            .templates
            .into_iter()
            .filter(|stored| stored.template.fits(save).is_ok())
            .collect()
    }

    /// Keeps `template` under `key` (saving it again), or under a new key
    /// made from its name.
    pub fn save(&self, template: &Template, key: Option<&str>) -> Result<Stored, StoreError> {
        template.check()?;
        self.ensure_dir()?;
        let text = template.to_json();
        let io = |error: crate::ArchiveFsError| StoreError(format!("could not save: {error}"));
        let key = match key {
            Some(key) => {
                if !is_key(key) {
                    return Err(StoreError(format!("“{key}” is not a template file name")));
                }
                let path = self.path(key);
                crate::atomic_text::write(&path, &text).map_err(io)?;
                key.to_string()
            }
            None => {
                let base = slug(&template.name);
                let mut attempt = 1;
                loop {
                    let key = if attempt == 1 {
                        base.clone()
                    } else {
                        format!("{base}-{attempt}")
                    };
                    if is_reserved(&key) {
                        attempt += 1;
                        continue;
                    }
                    match crate::atomic_text::create_new_private(&self.path(&key), text.as_bytes())
                    {
                        Ok(()) => break key,
                        Err(crate::ArchiveFsError::Io { source, .. })
                            if source.kind() == std::io::ErrorKind::AlreadyExists
                                && attempt < 1000 =>
                        {
                            attempt += 1;
                        }
                        Err(error) => return Err(io(error)),
                    }
                }
            }
        };
        Ok(Stored {
            path: self.path(&key),
            key,
            template: template.clone(),
        })
    }

    /// Adds the template in the file at `path` (shared by someone, or
    /// exported earlier) under a new key. It is checked like any template,
    /// never replaces one already kept, and is accepted only if the person
    /// already accepted exactly this layout.
    pub fn import(&self, path: &Path) -> Result<Stored, StoreError> {
        let text = read_text(path)?;
        let template = Template::from_json(&text)?;
        self.save(&template, None)
    }

    /// Writes `stored` to a new file at `destination` to share; an existing
    /// file is never overwritten.
    pub fn export(&self, stored: &Stored, destination: &Path) -> Result<(), StoreError> {
        stored.template.check()?;
        crate::atomic_text::create_new_private(destination, stored.template.to_json().as_bytes())
            .map_err(|error| match error {
                crate::ArchiveFsError::Io { source, .. }
                    if source.kind() == std::io::ErrorKind::AlreadyExists =>
                {
                    StoreError(format!(
                        "{} already exists: choose a new file name",
                        destination.display()
                    ))
                }
                error => StoreError(format!("could not export: {error}")),
            })
    }

    /// Stops offering `stored` for saves of `game` (linking never changes
    /// what it reads or writes, so acceptance is kept).
    pub fn unlink(&self, stored: &Stored, game: &str) -> Result<Stored, StoreError> {
        let mut template = stored.template.clone();
        template.recognise.games.retain(|linked| linked != game);
        self.save(&template, Some(&stored.key))
    }

    /// Whether the person accepted exactly this layout.
    pub fn accepted(&self, template: &Template) -> bool {
        self.accepted_digests()
            .contains(&template.material_digest())
    }

    /// Records that the person accepts this template as it is now.
    pub fn accept(&self, template: &Template) -> Result<(), StoreError> {
        template.check()?;
        self.ensure_dir()?;
        let mut digests = self.accepted_digests();
        if !digests.insert(template.material_digest()) {
            return Ok(());
        }
        let text = serde_json::to_string_pretty(&digests).expect("always serialises");
        crate::atomic_text::write(&self.dir.join(ACCEPTED), &text)
            .map_err(|error| StoreError(format!("could not record the acceptance: {error}")))
    }

    /// Remembers a template for the save file at `save` (an absolute path),
    /// and for no other file.
    pub fn remember(&self, save: &Path, remembered: &Remembered) -> Result<(), StoreError> {
        if !save.is_absolute() || !is_key(&remembered.template) {
            return Err(StoreError(
                "only a template for a save's full path is remembered".into(),
            ));
        }
        self.ensure_dir()?;
        let mut all = self.remembered_all();
        if all.get(save) == Some(remembered) {
            return Ok(());
        }
        if !all.contains_key(save) && all.len() >= MAX_REMEMBERED {
            return Err(StoreError(format!(
                "at most {MAX_REMEMBERED} saves can have a remembered template"
            )));
        }
        all.insert(save.to_path_buf(), remembered.clone());
        self.write_remembered(&all)
    }

    /// The template remembered for the save file at `save`, if any.
    pub fn remembered(&self, save: &Path) -> Option<Remembered> {
        self.remembered_all().remove(save)
    }

    /// Forgets the template remembered for the save file at `save`.
    pub fn forget(&self, save: &Path) -> Result<(), StoreError> {
        let mut all = self.remembered_all();
        if all.remove(save).is_none() {
            return Ok(());
        }
        self.write_remembered(&all)
    }

    fn remembered_all(&self) -> BTreeMap<PathBuf, Remembered> {
        read_text(&self.dir.join(REMEMBERED))
            .ok()
            .and_then(|text| serde_json::from_str::<BTreeMap<PathBuf, Remembered>>(&text).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|(path, kept)| path.is_absolute() && is_key(&kept.template))
            .take(MAX_REMEMBERED)
            .collect()
    }

    fn write_remembered(&self, all: &BTreeMap<PathBuf, Remembered>) -> Result<(), StoreError> {
        let text = serde_json::to_string_pretty(all).expect("always serialises");
        crate::atomic_text::write(&self.dir.join(REMEMBERED), &text)
            .map_err(|error| StoreError(format!("could not remember the template: {error}")))
    }

    fn accepted_digests(&self) -> BTreeSet<String> {
        read_text(&self.dir.join(ACCEPTED))
            .ok()
            .and_then(|text| serde_json::from_str::<BTreeSet<String>>(&text).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|digest| digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect()
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.json"))
    }

    fn ensure_dir(&self) -> Result<(), StoreError> {
        let fail = |error: std::io::Error| StoreError(format!("{}: {error}", self.dir.display()));
        match fs::symlink_metadata(&self.dir) {
            Ok(meta) if meta.is_dir() => Ok(()),
            Ok(_) => Err(StoreError(format!(
                "{} is not a folder",
                self.dir.display()
            ))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)
                .map_err(fail),
            Err(error) => Err(fail(error)),
        }
    }
}

/// A bounded read of a regular file, never through a symbolic link.
fn read_text(path: &Path) -> Result<String, StoreError> {
    let fail = |why: String| StoreError(format!("{}: {why}", path.display()));
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| fail(error.to_string()))?;
    let meta = file.metadata().map_err(|error| fail(error.to_string()))?;
    if !meta.is_file() || meta.len() > MAX_TEMPLATE_BYTES {
        return Err(fail("not a template file of a supported size".into()));
    }
    let mut text = String::new();
    file.take(MAX_TEMPLATE_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| fail(error.to_string()))?;
    Ok(text)
}

/// The store's own bookkeeping files share its folder: a template may never
/// take their names, or it would be overwritten and left out of the list.
fn is_reserved(key: &str) -> bool {
    [ACCEPTED, REMEMBERED]
        .iter()
        .any(|file| file.strip_suffix(".json") == Some(key))
}

fn is_key(key: &str) -> bool {
    !key.is_empty()
        && !is_reserved(key)
        && key.len() <= 80
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A file name from a template name: lowercase letters, digits and dashes.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 60 {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "template".into()
    } else {
        out
    }
}
