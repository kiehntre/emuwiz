//! Where templates are kept, and which ones the person has accepted.
//!
//! One JSON file per template in EmuWiz's data folder (`save-templates/`),
//! readable and shareable as it is. Acceptances are kept beside them by
//! material digest ([`super::Template::material_digest`]): accepting covers
//! exactly the layout accepted, so any change to which saves a template fits
//! or which bytes it reads and writes needs accepting again, and renaming a
//! value does not.

use super::{MAX_TEMPLATE_BYTES, Template, TemplateError};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const ACCEPTED: &str = "accepted.json";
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
                    && path.file_name().is_some_and(|name| name != ACCEPTED)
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

fn is_key(key: &str) -> bool {
    !key.is_empty()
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
