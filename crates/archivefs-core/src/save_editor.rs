//! Game-specific save editing (Project Morpheus).
//!
//! A save is read once into memory and recognised by exactly one documented
//! format, by its own content (markers, checksums and structure), never by
//! its file name. Anything else is refused. Every edit happens on the copy in
//! memory; after each edit the format's checksums are recomputed and the
//! whole save must still be recognised by the same format, or the edit is
//! rejected.
//!
//! Nothing here writes a live save itself. [`commit`] hands the edited bytes
//! to the existing guarded single-file restore
//! ([`crate::save_snapshots::single_file_guard`]), which makes the backup,
//! the journal, the atomic replacement and the Undo. Memory cards are never
//! replaced: they are only exported as a new file.
//!
//! Layout facts (offsets, sizes, checksum rules) were taken from public
//! documentation and source listed in each format. The code is original,
//! except for value tables ported from game-tools-collection (MIT), which
//! `docs/THIRD_PARTY_NOTICES.md` lists.

pub mod commit;
mod definition;
pub mod diff;
mod ff7_card;
mod games_gb;
mod games_gba;
mod games_n64;
mod games_snes;
mod pokemon_gen1;
mod pokemon_gen3;
pub mod release;
mod sonic3k;
pub mod template;
mod zelda_lttp;

#[cfg(test)]
mod tests;

use release::{Identified, Release, Route, Standing};
use std::collections::BTreeSet;
use std::ops::Range;

/// Largest file the editor will open.
pub const MAX_SAVE_BYTES: u64 = 1024 * 1024;

/// What a person sees about one supported format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatInfo {
    pub id: &'static str,
    pub game: &'static str,
    pub platform: &'static str,
    /// What is and is not covered, in plain words.
    pub notes: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Number(u64),
    Toggle(bool),
    Text(String),
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(value) => write!(f, "{value}"),
            Self::Toggle(true) => f.write_str("Yes"),
            Self::Toggle(false) => f.write_str("No"),
            Self::Text(text) => f.write_str(text),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldKind {
    Number {
        min: u64,
        max: u64,
    },
    /// A named choice. A stored value outside the list is shown as a number.
    Choice(&'static [(u64, &'static str)]),
    Toggle,
    Text {
        max_chars: usize,
    },
    /// Shown, never edited.
    ReadOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Stable within one save, for example `party.1.hp`.
    pub id: String,
    pub group: String,
    pub label: String,
    pub kind: FieldKind,
    pub value: Value,
}

impl Field {
    fn new(
        id: impl Into<String>,
        group: &str,
        label: impl Into<String>,
        kind: FieldKind,
        value: Value,
    ) -> Self {
        Self {
            id: id.into(),
            group: group.to_string(),
            label: label.into(),
            kind,
            value,
        }
    }

    /// The value as a person should read it (choices by name).
    pub fn display(&self) -> String {
        self.show(&self.value)
    }

    fn show(&self, value: &Value) -> String {
        if let (FieldKind::Choice(options), Value::Number(number)) = (&self.kind, value) {
            return options
                .iter()
                .find(|(option, _)| option == number)
                .map_or_else(|| format!("Unknown ({number})"), |(_, name)| (*name).into());
        }
        value.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checksum {
    pub name: String,
    pub stored: u64,
    pub expected: u64,
}

impl Checksum {
    pub fn ok(&self) -> bool {
        self.stored == self.expected
    }
}

/// Whether some bytes are a save of one format.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Probe {
    /// Not this format at all.
    No,
    /// Certainly this format, but not safe to edit as it stands.
    /// `repairable`: only checksums are wrong.
    Damaged {
        reason: String,
        repairable: bool,
    },
    Valid,
}

trait SaveFormat: Sync {
    fn info(&self) -> FormatInfo;
    fn probe(&self, save: &[u8]) -> Probe;
    fn fields(&self, save: &[u8]) -> Vec<Field>;
    /// Writes one field. The caller has already checked the kind and range.
    fn write(&self, save: &mut [u8], id: &str, value: &Value) -> Result<(), EditError>;
    fn checksums(&self, save: &[u8]) -> Vec<Checksum>;
    /// Recomputes checksums in `save`, an edited copy of `original`.
    fn repair(&self, original: &[u8], save: &mut [u8]);
    /// Bytes this format may change. Everything else must stay identical.
    fn editable(&self, save: &[u8]) -> Vec<Range<usize>> {
        std::iter::once(0..save.len()).collect()
    }
    /// Whether the game would still load the same part of the save.
    fn same_layout(&self, _original: &[u8], _next: &[u8]) -> bool {
        true
    }
    /// The releases EmuWiz knows of.
    fn releases(&self) -> &'static [Release];
    /// Whether the save's own bytes allow `release`.
    fn fits(&self, save: &[u8], release: &Release) -> bool {
        (release.fits)(save)
    }
    /// The release a save names itself, as a memory card does.
    fn names(&self, _save: &[u8]) -> Option<&'static Release> {
        None
    }
    /// Fields whose edited values were not seen in the game yet, by id. A `*`
    /// stands for the rest of one part of an id.
    fn unseen(&self) -> &'static [&'static str] {
        &[]
    }
    /// Fields whose edits were seen only in part, and in which.
    fn partly(&self) -> (&'static [&'static str], &'static str) {
        (&[], "")
    }
    /// A container shared with other games: exported as a copy, never replaced.
    fn shared_container(&self) -> bool {
        false
    }
}

static FORMATS: [&dyn SaveFormat; 32] = [
    &pokemon_gen1::Gen1,
    &pokemon_gen3::RUBY_SAPPHIRE,
    &pokemon_gen3::EMERALD,
    &pokemon_gen3::FIRERED_LEAFGREEN,
    &zelda_lttp::Lttp,
    &sonic3k::Sonic3K,
    &ff7_card::Ff7Card,
    &games_n64::SUPER_MARIO_64,
    &games_n64::MARIO_KART_64,
    &games_n64::BANJO_KAZOOIE,
    &games_n64::OCARINA_OF_TIME,
    &games_n64::MAJORAS_MASK,
    &games_snes::SUPER_METROID,
    &games_snes::CHRONO_TRIGGER,
    &games_snes::DONKEY_KONG_COUNTRY,
    &games_snes::FINAL_FANTASY_VI,
    &games_snes::FINAL_FANTASY_VI_ADVANCE,
    &games_gb::LINKS_AWAKENING,
    &games_gb::LINKS_AWAKENING_DX,
    &games_gb::SUPER_MARIO_LAND_3,
    &games_gb::WARIO_LAND_II,
    &games_gb::WARIO_LAND_3,
    &games_gba::WARIO_LAND_4,
    &games_gb::POKEMON_GOLD_SILVER,
    &games_gb::POKEMON_CRYSTAL,
    &games_gb::ORACLE_OF_AGES,
    &games_gb::ORACLE_OF_SEASONS,
    &games_gba::MINISH_CAP,
    &games_gba::ARIA_OF_SORROW,
    &games_gba::ADVANCE_WARS,
    &games_gba::GOLDEN_SUN,
    &games_gba::GOLDEN_SUN_2,
];

/// Every format the editor supports, for display.
pub fn supported() -> Vec<FormatInfo> {
    FORMATS.iter().map(|format| format.info()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    Unsupported,
    Blank,
    Damaged {
        game: &'static str,
        reason: String,
    },
    Ambiguous(Vec<&'static str>),
    /// A built-in format recognises the save, so no user template is used.
    BuiltIn(&'static str),
    /// The user template cannot be used, or does not fit this save.
    Template(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str(
                "EmuWiz does not recognise this as a save it can edit. Only the games listed \
                 on this page are supported, and the save must pass that game's own checks.",
            ),
            Self::Blank => f.write_str(
                "This file holds no save data. Emulators create a blank file before the first \
                 in-game save.",
            ),
            Self::Damaged { game, reason } => {
                write!(
                    f,
                    "This looks like a {game} save, but it will not be edited: {reason}"
                )
            }
            Self::Ambiguous(games) => write!(
                f,
                "This save could belong to more than one supported game ({}), so EmuWiz will \
                 not guess.",
                games.join("; ")
            ),
            Self::BuiltIn(game) => write!(
                f,
                "EmuWiz has its own checked editor for {game}, which knows that game's checks, so \
                 it is used instead of a user template."
            ),
            Self::Template(why) => write!(f, "The template cannot open this save: {why}."),
        }
    }
}
impl std::error::Error for OpenError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    UnknownField(String),
    ReadOnly(String),
    OutOfRange {
        label: String,
        min: u64,
        max: u64,
    },
    WrongType(String),
    BadText(String),
    OutsideEditableArea,
    /// The release is unknown, untested or does not fit the save.
    NotEditable(String),
    /// The result no longer passes the game's checks; nothing was kept.
    InvalidResult(String),
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownField(id) => write!(f, "this save has no value named {id}"),
            Self::ReadOnly(label) => write!(f, "{label} cannot be edited"),
            Self::OutOfRange { label, min, max } => {
                write!(f, "{label} must be between {min} and {max}")
            }
            Self::WrongType(label) => write!(f, "{label} does not take that kind of value"),
            Self::BadText(why) | Self::NotEditable(why) => f.write_str(why),
            Self::OutsideEditableArea => f.write_str(
                "that byte belongs to another game's save or to the memory card itself, so it \
                 cannot be changed",
            ),
            Self::InvalidResult(why) => {
                write!(
                    f,
                    "the result would not be a valid save, so it was not kept: {why}"
                )
            }
        }
    }
}
impl std::error::Error for EditError {}

/// One proposed change, original first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub group: String,
    pub label: String,
    pub before: String,
    pub after: String,
    /// What was not tested of edits of this kind.
    pub gap: Option<Gap>,
}

/// Why an edit counts as not fully tested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    pub label: &'static str,
    pub why: &'static str,
}

const UNSEEN: Gap = Gap {
    label: "edit not tested in the game",
    why: "The value is stored where this game is documented to keep it, but an edited one was not \
          seen in the game itself. Try an edited copy first.",
};

const RAW: Gap = Gap {
    label: "bytes typed in directly",
    why: "Bytes were changed by place, so EmuWiz does not know what they mean to the game. Try an \
          edited copy first.",
};

fn gap(format: &dyn SaveFormat, id: &str) -> Option<Gap> {
    let (partly, why) = format.partly();
    if !seen_in(format.unseen(), id) {
        Some(UNSEEN)
    } else if !seen_in(partly, id) {
        Some(Gap {
            label: "edit partly tested",
            why,
        })
    } else {
        None
    }
}

fn seen_in(unseen: &[&str], id: &str) -> bool {
    !unseen.iter().any(|pattern| {
        let (mut want, mut have) = (pattern.split('.'), id.split('.'));
        loop {
            match (want.next(), have.next()) {
                (None, None) => return true,
                (Some(want), Some(have))
                    if want == have
                        || want
                            .strip_suffix('*')
                            .is_some_and(|it| have.starts_with(it)) => {}
                _ => return false,
            }
        }
    })
}

/// What reads and writes an opened save.
#[derive(Clone)]
enum Format {
    BuiltIn(&'static dyn SaveFormat),
    /// A person's template, checked when the save was opened.
    User(std::sync::Arc<template::Compiled>),
}

impl Format {
    fn get(&self) -> &dyn SaveFormat {
        match self {
            Self::BuiltIn(format) => *format,
            Self::User(template) => template.as_ref(),
        }
    }
}

/// An opened save: the original bytes, and the edited copy.
#[derive(Clone)]
pub struct SaveDocument {
    format: Format,
    /// A user template the person has accepted as it is now.
    accepted: bool,
    original: Vec<u8>,
    working: Vec<u8>,
    /// Bytes were typed in directly, which no field's evidence covers.
    raw: bool,
    /// Opened with wrong checksums; edits wait until they are repaired.
    needs_repair: Option<String>,
    /// The release of the game that wrote it.
    identified: Option<Identified>,
}

impl std::fmt::Debug for SaveDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveDocument")
            .field("format", &self.format.get().info().id)
            .field("template", &self.template_digest())
            .field("bytes", &self.original.len())
            .finish_non_exhaustive()
    }
}

impl SaveDocument {
    pub fn open(bytes: Vec<u8>) -> Result<Self, OpenError> {
        if bytes.is_empty() || bytes.iter().all(|b| *b == bytes[0]) {
            return Err(OpenError::Blank);
        }
        let mut valid = Vec::new();
        let mut damaged = None;
        for format in FORMATS {
            match format.probe(&bytes) {
                Probe::No => {}
                Probe::Valid => valid.push(format),
                Probe::Damaged { reason, repairable } => {
                    if damaged.is_none() {
                        damaged = Some((format, reason, repairable));
                    }
                }
            }
        }
        if valid.len() > 1 {
            return Err(OpenError::Ambiguous(
                valid.iter().map(|format| format.info().game).collect(),
            ));
        }
        let (format, needs_repair) = match (valid.pop(), damaged) {
            (Some(format), _) => (format, None),
            (None, Some((format, reason, true))) => (format, Some(reason)),
            (None, Some((format, reason, false))) => {
                return Err(OpenError::Damaged {
                    game: format.info().game,
                    reason,
                });
            }
            (None, None) => return Err(OpenError::Unsupported),
        };
        let identified = format.names(&bytes).map(|release| Identified {
            release,
            route: Route::Save,
        });
        Ok(Self {
            format: Format::BuiltIn(format),
            accepted: false,
            working: bytes.clone(),
            raw: false,
            original: bytes,
            needs_repair,
            identified,
        })
    }

    /// Opens a save with a user template the person chose. Refused when a
    /// built-in format recognises the save, or the template does not fit it.
    /// `accepted`: the person accepted this template as it is now
    /// ([`template::store::TemplateStore::accepted`]); until then the values
    /// are shown, never edited.
    pub fn open_with_template(
        bytes: Vec<u8>,
        template: &template::Template,
        accepted: bool,
    ) -> Result<Self, OpenError> {
        match Self::open(bytes.clone()) {
            Err(OpenError::Blank) => return Err(OpenError::Blank),
            Ok(document) => return Err(OpenError::BuiltIn(document.info().game)),
            Err(OpenError::Damaged { game, .. }) => return Err(OpenError::BuiltIn(game)),
            Err(OpenError::Ambiguous(games)) => {
                return Err(OpenError::BuiltIn(
                    games.first().copied().unwrap_or("a game"),
                ));
            }
            Err(OpenError::Unsupported | OpenError::BuiltIn(_) | OpenError::Template(_)) => {}
        }
        let compiled =
            template::Compiled::new(template).map_err(|error| OpenError::Template(error.0))?;
        compiled
            .template
            .fits(&bytes)
            .map_err(OpenError::Template)?;
        Ok(Self {
            format: Format::User(std::sync::Arc::new(compiled)),
            accepted,
            working: bytes.clone(),
            raw: false,
            original: bytes,
            needs_repair: None,
            identified: None,
        })
    }

    /// The user template this save was opened with, if any.
    pub fn user_template(&self) -> Option<&template::Template> {
        match &self.format {
            Format::User(compiled) => Some(&compiled.template),
            Format::BuiltIn(_) => None,
        }
    }

    fn template_digest(&self) -> Option<&str> {
        match &self.format {
            Format::User(compiled) => Some(&compiled.digest),
            Format::BuiltIn(_) => None,
        }
    }

    pub fn info(&self) -> FormatInfo {
        self.format.get().info()
    }

    /// The releases of this game EmuWiz knows of.
    pub fn releases(&self) -> &'static [Release] {
        self.format.get().releases()
    }

    /// The save says itself which release wrote it, so there is no choice.
    pub fn named_by_save(&self) -> bool {
        matches!(
            self.identified,
            Some(Identified {
                route: Route::Save,
                ..
            })
        )
    }

    pub fn identified(&self) -> Option<&Identified> {
        self.identified.as_ref()
    }

    /// Records which release wrote the save. Whether it may be edited is
    /// still decided by [`Self::standing`]. Not while there are changes.
    pub fn identify(&mut self, identified: Option<Identified>) -> Result<(), EditError> {
        if self.user_template().is_some() {
            return Err(EditError::NotEditable(
                "a user template has no releases to choose from".into(),
            ));
        }
        if self.is_changed() {
            return Err(EditError::NotEditable(
                "discard your changes before choosing another release".into(),
            ));
        }
        if self.named_by_save() {
            return Err(EditError::NotEditable(
                "the save names its own release".into(),
            ));
        }
        if let Some(Identified { release, .. }) = &identified
            && !self
                .releases()
                .iter()
                .any(|known| std::ptr::eq(known, *release))
        {
            return Err(EditError::NotEditable(
                "that is a release of another game".into(),
            ));
        }
        self.identified = identified;
        Ok(())
    }

    /// Whether this save may be changed, and why.
    pub fn standing(&self) -> Standing {
        if let Some(template) = self.user_template() {
            let name = &template.name;
            // The template's checksums are checked on this very save before
            // it may write: one that does not match means the description,
            // not the save, is probably wrong.
            let wrong: Vec<String> = self
                .format
                .get()
                .checksums(&self.original)
                .into_iter()
                .filter(|sum| !sum.ok())
                .map(|sum| sum.name)
                .collect();
            if !wrong.is_empty() {
                return Standing {
                    can_edit: false,
                    values_known: true,
                    text: format!(
                        "The checksum “{}” that “{name}” describes does not match this save, so \
                         the description is probably wrong for it. EmuWiz will not write with \
                         this template; check it against your copies in the editor creator.",
                        wrong.join("”, “")
                    ),
                };
            }
            return Standing {
                can_edit: self.accepted,
                values_known: true,
                text: if self.accepted {
                    format!(
                        "User-defined template “{name}”, accepted by you. EmuWiz has not \
                         verified it: only the values it names can change."
                    )
                } else {
                    format!(
                        "User-defined template “{name}”: accept it before editing. EmuWiz has \
                         not verified it."
                    )
                },
            };
        }
        release::standing(self.releases(), self.identified(), |release| {
            self.format.get().fits(&self.original, release)
        })
    }

    /// The release, or the kind of value changed, was not fully tested: a
    /// copy is safer than replacing.
    pub fn untried(&self) -> bool {
        self.release_untried() || self.changes().iter().any(|change| change.gap.is_some())
    }

    pub fn release_untried(&self) -> bool {
        // A user template has no release; it was accepted as a whole instead.
        if self.user_template().is_some() {
            return false;
        }
        self.identified
            .as_ref()
            .is_none_or(|known| known.release.support != release::Support::Verified)
    }

    /// What was not tested of edits of this field, if anything.
    pub fn gap(&self, id: &str) -> Option<Gap> {
        gap(self.format.get(), id)
    }

    fn editable(&self) -> Result<(), EditError> {
        match self.standing() {
            Standing { can_edit: true, .. } => Ok(()),
            Standing { text, .. } => Err(EditError::NotEditable(text)),
        }
    }

    pub fn original(&self) -> &[u8] {
        &self.original
    }

    pub fn working(&self) -> &[u8] {
        &self.working
    }

    /// Why the save needs its checksums repaired before anything else.
    pub fn needs_repair(&self) -> Option<&str> {
        self.needs_repair.as_deref()
    }

    /// Exported as a copy only, never written back over the original.
    pub fn export_only(&self) -> bool {
        self.format.get().shared_container()
    }

    /// Named values of the edited copy (none while a repair is needed).
    pub fn fields(&self) -> Vec<Field> {
        if self.needs_repair.is_some() {
            return Vec::new();
        }
        self.format.get().fields(&self.working)
    }

    pub fn checksums(&self) -> Vec<Checksum> {
        self.format.get().checksums(&self.working)
    }

    pub fn is_changed(&self) -> bool {
        self.working != self.original
    }

    pub fn discard_changes(&mut self) {
        self.working.clone_from(&self.original);
        self.raw = false;
        if let Probe::Damaged { reason, .. } = self.format.get().probe(&self.original) {
            self.needs_repair = Some(reason);
        }
    }

    /// Recomputes the documented checksums of the edited copy.
    pub fn repair_checksums(&mut self) -> Result<(), EditError> {
        let mut next = self.working.clone();
        self.format.get().repair(&self.original, &mut next);
        self.accept(next)?;
        self.needs_repair = None;
        Ok(())
    }

    /// Sets one named value, then re-checks the whole save.
    pub fn set(&mut self, id: &str, value: &Value) -> Result<(), EditError> {
        let field = self
            .fields()
            .into_iter()
            .find(|field| field.id == id)
            .ok_or_else(|| EditError::UnknownField(id.to_string()))?;
        self.editable()?;
        match (&field.kind, value) {
            (FieldKind::ReadOnly, _) => return Err(EditError::ReadOnly(field.label)),
            (FieldKind::Number { min, max }, Value::Number(number)) => {
                if number < min || number > max {
                    return Err(EditError::OutOfRange {
                        label: field.label,
                        min: *min,
                        max: *max,
                    });
                }
            }
            (FieldKind::Choice(options), Value::Number(number)) => {
                if !options.iter().any(|(option, _)| option == number) {
                    return Err(EditError::WrongType(field.label));
                }
            }
            (FieldKind::Toggle, Value::Toggle(_)) => {}
            (FieldKind::Text { max_chars }, Value::Text(text)) => {
                if text.is_empty() || text.chars().count() > *max_chars {
                    return Err(EditError::BadText(format!(
                        "{} must be 1 to {max_chars} characters",
                        field.label
                    )));
                }
            }
            _ => return Err(EditError::WrongType(field.label)),
        }
        if field.value == *value {
            return Ok(());
        }
        let mut next = self.working.clone();
        self.format.get().write(&mut next, id, value)?;
        self.format.get().repair(&self.original, &mut next);
        let stored = self
            .format
            .get()
            .fields(&next)
            .into_iter()
            .find(|field| field.id == id)
            .map(|field| field.value);
        if stored.as_ref() != Some(value) {
            return Err(EditError::InvalidResult(
                "the value does not read back as entered".into(),
            ));
        }
        self.accept(next)
    }

    /// Changes one byte, then recomputes checksums and re-checks the save.
    ///
    /// Refused for a save opened with a user template: a raw byte could flip
    /// bits a value does not own, go past its limits or write an invalid
    /// digit, and still pass the template's checks. Its values are changed
    /// through [`Self::set`] only.
    pub fn set_byte(&mut self, offset: usize, value: u8) -> Result<(), EditError> {
        if matches!(self.format, Format::User(_)) {
            return Err(EditError::NotEditable(
                "a save opened with your own template is changed through its named values \
                 only, not byte by byte"
                    .into(),
            ));
        }
        if self.needs_repair.is_some() {
            return Err(EditError::InvalidResult(
                "repair the checksums first".into(),
            ));
        }
        let mut next = self.working.clone();
        *next.get_mut(offset).ok_or(EditError::OutsideEditableArea)? = value;
        self.format.get().repair(&self.original, &mut next);
        self.accept(next)?;
        self.raw = true;
        Ok(())
    }

    fn accept(&mut self, next: Vec<u8>) -> Result<(), EditError> {
        self.check(&next)?;
        self.working = next;
        Ok(())
    }

    /// The rules every edited save must meet before it may leave memory.
    fn check(&self, next: &[u8]) -> Result<(), EditError> {
        self.editable()?;
        if next.len() != self.original.len() {
            return Err(EditError::InvalidResult("the size changed".into()));
        }
        let editable = self.format.get().editable(&self.original);
        let outside = diff::ranges(&self.original, next).iter().any(|changed| {
            !editable
                .iter()
                .any(|ok| ok.start <= changed.start && changed.end <= ok.end)
        });
        if outside {
            return Err(EditError::OutsideEditableArea);
        }
        if let Format::User(compiled) = &self.format {
            let after = compiled.checksums(next);
            if after.iter().any(|sum| !sum.ok()) {
                return Err(EditError::InvalidResult(
                    "a checksum the template describes would be wrong".into(),
                ));
            }
            // An edit may not change which save slots are in use.
            let names = |sums: Vec<Checksum>| sums.into_iter().map(|s| s.name).collect::<Vec<_>>();
            if names(after) != names(compiled.checksums(&self.original)) {
                return Err(EditError::InvalidResult(
                    "the edit would change which save slots are in use".into(),
                ));
            }
        }
        match self.format.get().probe(next) {
            Probe::Valid => {
                let names = |save: &[u8]| {
                    let sums = self.format.get().checksums(save).into_iter();
                    sums.map(|sum| sum.name).collect::<Vec<_>>()
                };
                if names(&self.original) != names(next)
                    || !self.format.get().same_layout(&self.original, next)
                {
                    return Err(EditError::InvalidResult(
                        "the game would load a different save file or slot".into(),
                    ));
                }
                Ok(())
            }
            Probe::No => Err(EditError::InvalidResult(
                "the game would no longer recognise it".into(),
            )),
            Probe::Damaged { reason, .. } => Err(EditError::InvalidResult(reason)),
        }
    }

    /// The edited bytes, if they are valid and differ from the original.
    pub fn finished(&self) -> Result<&[u8], EditError> {
        if !self.is_changed() {
            return Err(EditError::InvalidResult("nothing has been changed".into()));
        }
        self.check(&self.working)?;
        match (&self.format, Self::open(self.working.clone())) {
            // No other supported game may claim the result either.
            (Format::BuiltIn(_), Err(error)) => {
                return Err(EditError::InvalidResult(error.to_string()));
            }
            (Format::BuiltIn(_), Ok(_)) => {}
            // Nor may any built-in game claim what a template wrote.
            (Format::User(_), Err(OpenError::Unsupported | OpenError::Blank)) => {}
            (Format::User(_), _) => {
                return Err(EditError::InvalidResult(
                    "an EmuWiz built-in format would now recognise the save".into(),
                ));
            }
        }
        Ok(&self.working)
    }

    /// Named changes first, then any bytes no named value explains.
    pub fn changes(&self) -> Vec<Change> {
        if !self.is_changed() {
            return Vec::new();
        }
        // A damaged original is compared as it reads once repaired.
        let mut base = self.original.clone();
        if !matches!(self.format.get().probe(&base), Probe::Valid) {
            self.format.get().repair(&self.original, &mut base);
        }
        let mut changes = match self.format.get().probe(&base) {
            Probe::Valid => field_changes(
                self.format.get(),
                &self.format.get().fields(&base),
                &self.fields(),
            ),
            _ => Vec::new(),
        };
        let after = self.format.get().checksums(&self.working);
        for (old, new) in self
            .format
            .get()
            .checksums(&self.original)
            .iter()
            .zip(&after)
        {
            if old.stored != new.stored {
                changes.push(Change {
                    group: "Checksums".into(),
                    label: new.name.clone(),
                    before: format!("{:X}", old.stored),
                    after: format!("{:X}", new.stored),
                    gap: None,
                });
            }
        }
        let bytes: usize = diff::ranges(&self.original, &self.working)
            .iter()
            .map(ExactSizeIterator::len)
            .sum();
        changes.push(Change {
            group: "File".into(),
            label: "Bytes that differ from the original".into(),
            before: "0".into(),
            after: bytes.to_string(),
            gap: self.raw.then_some(RAW),
        });
        changes
    }
}

/// One named value that differs between two saves of the same game.
pub fn compare_fields(left: &SaveDocument, right: &SaveDocument) -> Option<Vec<Change>> {
    if left.info().id != right.info().id || left.template_digest() != right.template_digest() {
        return None;
    }
    let mut changes = field_changes(left.format.get(), &left.fields(), &right.fields());
    // Nothing is edited here.
    changes.iter_mut().for_each(|change| change.gap = None);
    Some(changes)
}

/// Every value that differs, including those only one side has and those
/// whose meaning changed (another item in the same bag slot).
fn field_changes(format: &dyn SaveFormat, a: &[Field], b: &[Field]) -> Vec<Change> {
    let mut met = BTreeSet::new();
    let mut changes = Vec::new();
    for field in a.iter().chain(b) {
        if !met.insert(&field.id) {
            continue;
        }
        let old = a.iter().find(|other| other.id == field.id);
        let new = b.iter().find(|other| other.id == field.id);
        let same_name = match (old, new) {
            (Some(old), Some(new)) => old.label == new.label && old.group == new.group,
            _ => true,
        };
        if same_name && old.map(|f| &f.value) == new.map(|f| &f.value) {
            continue;
        }
        let show = |side: Option<&Field>| match side {
            None => "not present".to_string(),
            Some(side) if same_name => side.display(),
            Some(side) => format!("{}, {}: {}", side.group, side.label, side.display()),
        };
        changes.push(Change {
            group: field.group.clone(),
            label: field.label.clone(),
            before: show(old),
            after: show(new),
            gap: gap(format, &field.id),
        });
    }
    changes
}

// --- small byte helpers shared by the formats -----------------------------

fn u16le(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32le(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u16be(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
    bytes[at..at + value.len()].copy_from_slice(value);
}

/// Big-endian binary-coded decimal. `None` when a digit is not decimal.
fn bcd(bytes: &[u8]) -> Option<u64> {
    bytes.iter().try_fold(0u64, |sum, byte| {
        let (high, low) = (byte >> 4, byte & 15);
        (high < 10 && low < 10).then(|| sum * 100 + u64::from(high * 10 + low))
    })
}

fn put_bcd(bytes: &mut [u8], mut value: u64) {
    for byte in bytes.iter_mut().rev() {
        let pair = (value % 100) as u8;
        *byte = ((pair / 10) << 4) | (pair % 10);
        value /= 100;
    }
}

fn number(value: &Value) -> Result<u64, EditError> {
    match value {
        Value::Number(number) => Ok(*number),
        Value::Toggle(on) => Ok(u64::from(*on)),
        Value::Text(_) => Err(EditError::WrongType("this value".into())),
    }
}

fn set_bit(byte: &mut u8, bit: u32, on: bool) {
    if on {
        *byte |= 1 << bit;
    } else {
        *byte &= !(1 << bit);
    }
}
