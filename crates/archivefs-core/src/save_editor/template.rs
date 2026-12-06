//! User-defined save templates (Save Editor Creator).
//!
//! A template is declarative data that a person makes, keeps and later
//! shares: which saves it fits (their size, and optionally bytes that must be
//! present) and where each value sits (position, size, byte order, digits or
//! bits, range, name). It is never code. Every template is checked
//! ([`Template::check`]) before it is used, and anything it does not describe
//! stays exactly as it was: an edit may only change the bytes of the fields it
//! names.
//!
//! A template is opened through the same engine as the built-in formats
//! ([`super::SaveDocument::open_with_template`]), so the preview, the backup,
//! the journal and Undo are the ones every edit already goes through. It is
//! kept apart from them on purpose:
//!
//! - It is only ever used when the person picks it. Automatic recognition
//!   ([`super::SaveDocument::open`]) never considers templates, so a template
//!   never names a game and is never evidence of identity.
//! - Fitting a save's size (and markers) never ties a template to that save.
//!   A save list suggests a template only for a save whose existing game
//!   identity the person bound it to ([`Recognise::games`]); any other save
//!   that merely fits is opened with a template only after the person picks
//!   it for that save and confirms.
//! - A save a built-in format recognises is not opened with a template: the
//!   built-in one knows its checksums and checks, and a template does not.
//! - It is never verified. Before its first use, and again after any change
//!   to what it reads or writes, the person accepts it ([`store`]).

pub mod checksum;
pub mod discovery;
pub mod store;
#[cfg(test)]
mod tests;

use super::definition::Num;
use super::release::Release;
use super::{
    Checksum, EditError, Field, FieldKind, FormatInfo, MAX_SAVE_BYTES, Probe, SaveFormat, Value,
    number,
};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// The value of every template's `format`.
pub const FORMAT: &str = "emuwiz-save-template";
/// The newest template version this EmuWiz reads and writes.
/// Version 2 adds checksums; a template without them stays version 1, so
/// older EmuWiz builds still read it.
pub const VERSION: u32 = 2;
/// Limits that keep a template small and its checks cheap.
pub const MAX_FIELDS: usize = 512;
pub const MAX_MARKERS: usize = 16;
/// Games one template can be bound to.
pub const MAX_GAMES: usize = 64;
pub const MAX_MARKER_BYTES: usize = 64;
pub const MAX_TEXT_CHARS: usize = 120;
pub const MAX_NOTES_CHARS: usize = 4000;
pub const MAX_ID_CHARS: usize = 64;
/// Largest template file read.
pub const MAX_TEMPLATE_BYTES: u64 = 512 * 1024;

/// What every user template shows where a built-in format shows its game.
pub(super) const USER_TEMPLATE: FormatInfo = FormatInfo {
    id: "user-template",
    game: "User-defined template",
    platform: "",
    notes: "Made by a person, not a format EmuWiz has verified.",
};

/// A save format described by a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    /// Always [`FORMAT`].
    pub format: String,
    pub version: u32,
    /// What the person called it.
    pub name: String,
    /// What the person says it is for. Shown, never used as identity.
    #[serde(default)]
    pub game: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub notes: String,
    pub recognise: Recognise,
    pub fields: Vec<TemplateField>,
    /// Checksums the game keeps (template version 2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checksums: Vec<checksum::TemplateChecksum>,
}

/// Which saves a template fits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recognise {
    /// The exact size of the file.
    pub size: u64,
    /// Bytes that must be present, for example a game's own name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    /// The games the person confirmed this template is for, as the existing
    /// save identity names them ([`crate::save_editor::commit::game_key`]):
    /// a product code the game wrote into its save, or the game file an
    /// emulator ties the save to. Several entries share one template between
    /// compatible games or regions. Only these saves are offered it
    /// automatically; it is not part of what the person accepts, because it
    /// changes no byte the template reads or writes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub games: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marker {
    pub at: u64,
    /// The bytes, as hexadecimal digits.
    pub hex: String,
}

/// One value in the save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateField {
    /// Stable within the template, for example `lives`.
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// Position in the file, counted in bytes from 0.
    pub at: u64,
    /// Bytes the value takes: 1 to 4.
    pub size: u8,
    #[serde(default)]
    pub order: ByteOrder,
    #[serde(default)]
    pub encoding: Encoding,
    /// Only some bits of those bytes (binary values only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bits: Option<Bits>,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ByteOrder {
    /// Lowest byte first, as most Nintendo handhelds and PCs store numbers.
    #[default]
    Little,
    Big,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    #[default]
    Binary,
    /// Binary-coded decimal: each group of four bits is one digit.
    Bcd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bits {
    /// The lowest bit used, 0 being the lowest bit of the value.
    pub shift: u8,
    pub count: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Kind {
    /// A number from `min` to `max`. A stored value outside them is shown,
    /// never edited.
    Number { min: u64, max: u64 },
    /// One bit: on or off.
    Toggle,
}

/// Why a template cannot be used. Plain words, for the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateError(pub String);

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for TemplateError {}

fn refuse<T>(why: impl Into<String>) -> Result<T, TemplateError> {
    Err(TemplateError(why.into()))
}

impl Template {
    /// An empty template for saves of `size` bytes.
    pub fn new(name: impl Into<String>, size: u64) -> Self {
        Self {
            format: FORMAT.into(),
            version: 1,
            name: name.into(),
            game: String::new(),
            platform: String::new(),
            notes: String::new(),
            recognise: Recognise {
                size,
                markers: Vec::new(),
                games: Vec::new(),
            },
            fields: Vec::new(),
            checksums: Vec::new(),
        }
    }

    /// Reads and checks a template. Anything that is not exactly a template
    /// of a version this EmuWiz knows is refused.
    pub fn from_json(text: &str) -> Result<Self, TemplateError> {
        if text.len() as u64 > MAX_TEMPLATE_BYTES {
            return refuse("the template file is too large");
        }
        let template: Self = serde_json::from_str(text)
            .map_err(|error| TemplateError(format!("this is not a valid template: {error}")))?;
        template.check()?;
        Ok(template)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a template always serialises")
    }

    /// Everything a template must meet before it reads or writes a save.
    pub fn check(&self) -> Result<(), TemplateError> {
        if self.format != FORMAT {
            return refuse("this is not an EmuWiz save template");
        }
        if self.version == 0 || self.version > VERSION {
            return refuse(format!(
                "this template is version {}; this EmuWiz reads up to version {VERSION}",
                self.version
            ));
        }
        text("The template name", &self.name, MAX_TEXT_CHARS, true)?;
        text("The game", &self.game, MAX_TEXT_CHARS, false)?;
        text("The platform", &self.platform, MAX_TEXT_CHARS, false)?;
        text("The notes", &self.notes, MAX_NOTES_CHARS, false)?;
        let size = self.recognise.size;
        if size == 0 || size > MAX_SAVE_BYTES {
            return refuse(format!(
                "saves must be 1 to {MAX_SAVE_BYTES} bytes; the template says {size}"
            ));
        }
        if self.recognise.markers.len() > MAX_MARKERS {
            return refuse(format!("at most {MAX_MARKERS} required byte runs"));
        }
        if self.recognise.games.len() > MAX_GAMES {
            return refuse(format!("at most {MAX_GAMES} games for one template"));
        }
        for game in &self.recognise.games {
            text("A game the template is for", game, MAX_TEXT_CHARS, true)?;
        }
        for marker in &self.recognise.markers {
            let bytes = marker_bytes(marker)?;
            if marker.at.saturating_add(bytes.len() as u64) > size {
                return refuse(format!(
                    "required bytes at position {} lie past the end of the save",
                    marker.at
                ));
            }
        }
        if self.fields.is_empty() {
            return refuse("the template has no values yet");
        }
        if self.fields.len() > MAX_FIELDS {
            return refuse(format!("at most {MAX_FIELDS} values"));
        }
        // Which bits of each byte a field already uses.
        let mut used = std::collections::BTreeMap::<u64, u8>::new();
        let mut ids = std::collections::BTreeSet::new();
        for field in &self.fields {
            field.check(size)?;
            if !ids.insert(field.id.as_str()) {
                return refuse(format!("two values are both called “{}”", field.id));
            }
            for (at, mask) in field.byte_masks() {
                let seen = used.entry(at).or_default();
                if *seen & mask != 0 {
                    return refuse(format!(
                        "“{}” overlaps another value at position {at}",
                        field.label
                    ));
                }
                *seen |= mask;
            }
        }
        if !self.checksums.is_empty() && self.version < 2 {
            return refuse("checksums need a version 2 template");
        }
        if self.checksums.len() > checksum::MAX_CHECKSUMS {
            return refuse(format!("at most {} checksums", checksum::MAX_CHECKSUMS));
        }
        for sum in &self.checksums {
            sum.check(size)?;
            // A checksum's own bytes (in every slot) are not a value, nor
            // another checksum.
            for slot in sum.slots() {
                for at in slot.place() {
                    if used.insert(at as u64, 0xFF).is_some() {
                        return refuse(format!(
                            "checksum “{}” overlaps a value or another checksum at position \
                             {at}",
                            sum.name.trim()
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// A digest of everything that decides which saves the template fits and
    /// which bytes it reads and writes. Names, labels and notes are left out,
    /// so renaming a value is not a change the person has to accept again.
    pub fn material_digest(&self) -> String {
        /// Position, size, order, encoding, bits and kind of one value.
        type FieldFacts<'a> = (u64, u8, ByteOrder, Encoding, Option<Bits>, &'a Kind);
        #[derive(Serialize)]
        struct Material<'a> {
            version: u32,
            size: u64,
            markers: &'a [Marker],
            fields: Vec<FieldFacts<'a>>,
            // Left out when empty, so templates without checksums keep the
            // digest they were accepted with. Names are not material.
            #[serde(skip_serializing_if = "Vec::is_empty")]
            checksums: Vec<ChecksumLayout>,
        }
        type ChecksumLayout = (
            u64,
            u64,
            u64,
            Option<checksum::Span>,
            checksum::Algorithm,
            ByteOrder,
            checksum::Finish,
            Option<checksum::Repeat>,
        );
        let mut fields: Vec<_> = self
            .fields
            .iter()
            .map(|f| (f.at, f.size, f.order, f.encoding, f.bits, &f.kind))
            .collect();
        fields.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
        let material = Material {
            version: self.version,
            size: self.recognise.size,
            markers: &self.recognise.markers,
            fields,
            checksums: self
                .checksums
                .iter()
                .map(|c| {
                    (
                        c.at,
                        c.start,
                        c.end,
                        c.gap,
                        c.algorithm,
                        c.order,
                        c.finish,
                        c.repeat.clone(),
                    )
                })
                .collect(),
        };
        let bytes = serde_json::to_vec(&material).expect("always serialises");
        crate::save_continuity::sha256_hex(&bytes)
    }

    /// Whether the person bound this template to the game `key` names.
    pub fn is_for(&self, key: &str) -> bool {
        self.recognise.games.iter().any(|game| game == key)
    }

    /// Whether `save` is one this template fits, and if not why. Fitting is
    /// necessary, never sufficient: it does not say the save is this game's.
    pub fn fits(&self, save: &[u8]) -> Result<(), String> {
        if save.len() as u64 != self.recognise.size {
            return Err(format!(
                "the template is for saves of {} bytes; this file has {}",
                self.recognise.size,
                save.len()
            ));
        }
        for marker in &self.recognise.markers {
            let Ok(bytes) = marker_bytes(marker) else {
                return Err("the template's required bytes are not valid".into());
            };
            let at = marker.at as usize;
            if save.get(at..at + bytes.len()) != Some(bytes.as_slice()) {
                return Err(format!(
                    "the bytes the template requires at position {at} are not there"
                ));
            }
        }
        Ok(())
    }
}

fn text(what: &str, value: &str, most: usize, required: bool) -> Result<(), TemplateError> {
    if required && value.trim().is_empty() {
        return refuse(format!("{what} is empty"));
    }
    if value.chars().count() > most {
        return refuse(format!("{what} is longer than {most} characters"));
    }
    if value
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return refuse(format!("{what} holds control characters"));
    }
    Ok(())
}

fn marker_bytes(marker: &Marker) -> Result<Vec<u8>, TemplateError> {
    let hex = marker.hex.trim();
    if hex.is_empty()
        || !hex.len().is_multiple_of(2)
        || hex.len() / 2 > MAX_MARKER_BYTES
        || !hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return refuse(format!(
            "required bytes at position {} must be 1 to {MAX_MARKER_BYTES} bytes of hexadecimal",
            marker.at
        ));
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| {
                TemplateError(format!(
                    "required bytes at position {} are not hexadecimal",
                    marker.at
                ))
            })
        })
        .collect()
}

impl TemplateField {
    fn check(&self, save_size: u64) -> Result<(), TemplateError> {
        let id_ok = !self.id.is_empty()
            && self.id.len() <= MAX_ID_CHARS
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !id_ok {
            return refuse(format!(
                "the id “{}” must be 1 to {MAX_ID_CHARS} letters, digits, '_', '-' or '.'",
                self.id
            ));
        }
        text("A value's name", &self.label, MAX_TEXT_CHARS, true)?;
        text("A group name", &self.group, MAX_TEXT_CHARS, false)?;
        let label = &self.label;
        if !(1..=4).contains(&self.size) {
            return refuse(format!("“{label}” must take 1 to 4 bytes"));
        }
        if self.at.saturating_add(u64::from(self.size)) > save_size {
            return refuse(format!("“{label}” lies past the end of the save"));
        }
        if let Some(bits) = self.bits {
            if self.encoding == Encoding::Bcd {
                return refuse(format!(
                    "“{label}”: decimal digits cannot use only some bits"
                ));
            }
            if bits.count == 0 || u32::from(bits.shift) + u32::from(bits.count) > self.width_bits()
            {
                return refuse(format!("“{label}”: those bits are not inside its bytes"));
            }
        }
        let most = self.largest();
        match self.kind {
            Kind::Number { min, max } => {
                if min > max {
                    return refuse(format!("“{label}”: the lowest value is above the highest"));
                }
                if max > most {
                    return refuse(format!(
                        "“{label}”: {max} does not fit; the most it can hold is {most}"
                    ));
                }
            }
            Kind::Toggle => {
                if self.bits.is_none_or(|bits| bits.count != 1) {
                    return refuse(format!("“{label}”: an on/off value is exactly one bit"));
                }
            }
        }
        Ok(())
    }

    fn width_bits(&self) -> u32 {
        u32::from(self.size) * 8
    }

    /// The largest value the stored form can hold.
    pub fn largest(&self) -> u64 {
        match (self.encoding, self.bits) {
            (Encoding::Bcd, _) => 10u64.pow(u32::from(self.size) * 2) - 1,
            (Encoding::Binary, Some(bits)) => (1u64 << bits.count) - 1,
            (Encoding::Binary, None) => (1u64 << self.width_bits()) - 1,
        }
    }

    fn num(&self) -> Num {
        let (shift, bits) = self.bits.map_or((0, self.width_bits()), |bits| {
            (u32::from(bits.shift), u32::from(bits.count))
        });
        Num {
            bytes: usize::from(self.size),
            big: self.order == ByteOrder::Big,
            shift,
            bits,
            bcd: self.encoding == Encoding::Bcd,
        }
    }

    /// The bits of each byte this field uses.
    fn byte_masks(&self) -> Vec<(u64, u8)> {
        let size = usize::from(self.size);
        let value_mask: u64 = match self.bits {
            Some(bits) => ((1u64 << bits.count) - 1) << bits.shift,
            None => (1u64 << self.width_bits()) - 1,
        };
        (0..size)
            .map(|index| {
                // Byte `index` of the value (0 = lowest) sits here in the file.
                let place = if self.order == ByteOrder::Big {
                    size - 1 - index
                } else {
                    index
                };
                (self.at + place as u64, (value_mask >> (8 * index)) as u8)
            })
            .filter(|(_, mask)| *mask != 0)
            .collect()
    }

    fn range(&self) -> Range<usize> {
        let at = self.at as usize;
        at..at + usize::from(self.size)
    }
}

/// A checked template, ready to read and write saves.
#[derive(Debug)]
pub(super) struct Compiled {
    pub template: Template,
    pub digest: String,
}

impl Compiled {
    pub fn new(template: &Template) -> Result<Self, TemplateError> {
        template.check()?;
        Ok(Self {
            template: template.clone(),
            digest: template.material_digest(),
        })
    }

    fn field(&self, field: &TemplateField, save: &[u8]) -> Field {
        let num = field.num();
        let at = field.at as usize;
        let stored = num.get(save, at);
        let (kind, value) = match field.kind {
            Kind::Toggle => (FieldKind::Toggle, Value::Toggle(stored == 1)),
            Kind::Number { min, max } => {
                // Shown as it is, never edited, when it is not a value the
                // person said this place holds.
                let known = num.digits(save, at) && (min..=max).contains(&stored);
                let kind = if known {
                    FieldKind::Number { min, max }
                } else {
                    FieldKind::ReadOnly
                };
                (kind, Value::Number(stored))
            }
        };
        Field::new(&field.id, &field.group, &field.label, kind, value)
    }
}

impl SaveFormat for Compiled {
    fn info(&self) -> FormatInfo {
        USER_TEMPLATE
    }

    fn probe(&self, save: &[u8]) -> Probe {
        match self.template.fits(save) {
            Ok(()) => Probe::Valid,
            Err(_) => Probe::No,
        }
    }

    fn fields(&self, save: &[u8]) -> Vec<Field> {
        self.template
            .fields
            .iter()
            .map(|field| self.field(field, save))
            .collect()
    }

    fn write(&self, save: &mut [u8], id: &str, value: &Value) -> Result<(), EditError> {
        let field = self
            .template
            .fields
            .iter()
            .find(|field| field.id == id)
            .ok_or_else(|| EditError::UnknownField(id.into()))?;
        let number = number(value)?;
        if number > field.largest() {
            return Err(EditError::OutOfRange {
                label: field.label.clone(),
                min: 0,
                max: field.largest(),
            });
        }
        field.num().set(save, field.at as usize, number);
        Ok(())
    }

    /// Every checksum slot in use in `save`.
    fn checksums(&self, save: &[u8]) -> Vec<Checksum> {
        self.template
            .checksums
            .iter()
            .flat_map(|sum| sum.in_use(save))
            .map(|slot| Checksum {
                name: slot.name.clone(),
                stored: slot.stored(save),
                expected: slot.expected(save),
            })
            .collect()
    }

    /// Recomputes the checksums, in the order the template lists them, but
    /// only when every one was right in the save as opened: one that was not
    /// shows the description is wrong for this save, and then nothing is
    /// written by it (the edit is refused instead).
    fn repair(&self, original: &[u8], save: &mut [u8]) {
        let in_use: Vec<_> = self
            .template
            .checksums
            .iter()
            .flat_map(|sum| sum.in_use(original))
            .collect();
        if !in_use.iter().all(|slot| slot.ok(original)) {
            return;
        }
        // Slots in use as opened; one whose bytes did not change keeps its
        // value, so other slots are left exactly as they were.
        for slot in &in_use {
            slot.put(save);
        }
    }

    /// Only the bytes of the values the template names, and its checksums.
    fn editable(&self, _save: &[u8]) -> Vec<Range<usize>> {
        let fields = self.template.fields.iter().map(TemplateField::range);
        let sums = self
            .template
            .checksums
            .iter()
            .flat_map(|sum| sum.slots())
            .map(|slot| slot.place());
        fields.chain(sums).collect()
    }

    fn releases(&self) -> &'static [Release] {
        &[]
    }
}
