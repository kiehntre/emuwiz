//! Remembered picture-style choices, per game or per system, with Undo.
//!
//! Same shape and rules as the shared launch preferences
//! ([`crate::launch::launch_choice`]): game scope is keyed by the launch
//! plan's `(platform_id, game_key)` through
//! [`crate::launch::launch_choice::preference_game_key`], never a filename,
//! and a file that cannot be read is an error, never "nothing saved".
//! Choices live in their own small versioned file so the strictly-read
//! launch preferences file of an installed older EmuWiz is never touched.
//!
//! Every change records what the slot held before, so Undo restores exactly
//! the previous choice (or its absence). Only EmuWiz's own file is written,
//! atomically; no emulator configuration is read or changed here.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::presets::VisualPreset;
use crate::launch::launch_choice::preference_game_key;

pub const DISPLAY_PRESETS_FILE: &str = "display_presets.json";
const MAX_FILE_BYTES: u64 = 256 * 1024;
const FORMAT_VERSION: u32 = 1;
/// Undo steps kept; older ones are forgotten.
pub const MAX_UNDO_STEPS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayChoiceScope {
    /// Default for every game of `platform_id` in this emulator.
    System,
    /// Override for one game `(platform_id, game_key)`.
    Game,
}

/// One remembered choice. `preset: None` means "use the emulator's own
/// settings" explicitly, which lets one game opt out of a system default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayChoice {
    pub scope: DisplayChoiceScope,
    pub emulator: String,
    pub platform_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_key: Option<String>,
    pub preset: Option<VisualPreset>,
}

impl DisplayChoice {
    pub fn system(emulator: &str, platform_id: &str, preset: Option<VisualPreset>) -> Self {
        Self {
            scope: DisplayChoiceScope::System,
            emulator: emulator.into(),
            platform_id: platform_id.into(),
            game_key: None,
            preset,
        }
    }

    pub fn game(
        emulator: &str,
        platform_id: &str,
        game_key: &str,
        preset: Option<VisualPreset>,
    ) -> Self {
        Self {
            scope: DisplayChoiceScope::Game,
            emulator: emulator.into(),
            platform_id: platform_id.into(),
            game_key: Some(preference_game_key(game_key)),
            preset,
        }
    }

    fn slot(&self) -> Slot {
        Slot {
            scope: self.scope,
            emulator: self.emulator.clone(),
            platform_id: self.platform_id.clone(),
            game_key: self.game_key.clone(),
        }
    }

    fn validate(&self) -> Result<(), String> {
        self.slot().validate()
    }
}

/// Where a choice slot is: everything but the preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub scope: DisplayChoiceScope,
    pub emulator: String,
    pub platform_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_key: Option<String>,
}

impl Slot {
    pub fn new(
        scope: DisplayChoiceScope,
        emulator: &str,
        platform_id: &str,
        game_key: Option<&str>,
    ) -> Self {
        Self {
            scope,
            emulator: emulator.into(),
            platform_id: platform_id.into(),
            game_key: match scope {
                DisplayChoiceScope::System => None,
                DisplayChoiceScope::Game => game_key.map(preference_game_key),
            },
        }
    }

    fn validate(&self) -> Result<(), String> {
        let shape_ok = match self.scope {
            DisplayChoiceScope::System => self.game_key.is_none(),
            DisplayChoiceScope::Game => self.game_key.as_deref().is_some_and(|k| !k.is_empty()),
        };
        if !shape_ok || self.platform_id.is_empty() || self.emulator.is_empty() {
            return Err("A picture style needs an emulator, a system and, for one game, that game's identity.".into());
        }
        Ok(())
    }

    fn holds(&self, choice: &DisplayChoice) -> bool {
        *self == choice.slot()
    }
}

/// One recorded change: the slot and what it held before (`None` = nothing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayChange {
    pub slot: Slot,
    pub previous: Option<DisplayChoice>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayPresetsFile {
    pub version: u32,
    pub choices: Vec<DisplayChoice>,
    #[serde(default)]
    pub history: Vec<DisplayChange>,
}

/// Where the style for a launch came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayChoiceSource {
    Game,
    System,
}

pub fn default_display_presets_path() -> Result<PathBuf, String> {
    crate::app_dirs::config_path(DISPLAY_PRESETS_FILE).map_err(|error| error.to_string())
}

/// A missing file means nothing has been chosen yet. Anything else that is
/// not a small, regular, well-formed file is an error.
pub fn load_display_presets_at(path: &Path) -> Result<DisplayPresetsFile, String> {
    let file = match crate::launch::process_spawn::open_regular_file_nonblocking(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DisplayPresetsFile {
                version: FORMAT_VERSION,
                ..DisplayPresetsFile::default()
            });
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("{} is too large", path.display()));
    }
    let parsed: DisplayPresetsFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{} is not valid: {error}", path.display()))?;
    if parsed.version != FORMAT_VERSION {
        return Err(format!(
            "{} uses unsupported version {}",
            path.display(),
            parsed.version
        ));
    }
    for (index, choice) in parsed.choices.iter().enumerate() {
        choice.validate()?;
        if parsed.choices[..index]
            .iter()
            .any(|earlier| earlier.slot() == choice.slot())
        {
            return Err(format!(
                "{} saves more than one picture style for the same game or system",
                path.display()
            ));
        }
    }
    Ok(parsed)
}

/// The choice that applies to one game in one emulator: the game's own,
/// else the system default. `None` when nothing is chosen.
pub fn effective_display_choice<'a>(
    file: &'a DisplayPresetsFile,
    emulator: &str,
    platform_id: &str,
    game_key: Option<&str>,
) -> Option<(&'a DisplayChoice, DisplayChoiceSource)> {
    if let Some(key) = game_key.filter(|key| !key.is_empty()) {
        let slot = Slot::new(DisplayChoiceScope::Game, emulator, platform_id, Some(key));
        if let Some(choice) = file.choices.iter().find(|c| slot.holds(c)) {
            return Some((choice, DisplayChoiceSource::Game));
        }
    }
    let slot = Slot::new(DisplayChoiceScope::System, emulator, platform_id, None);
    file.choices
        .iter()
        .find(|c| slot.holds(c))
        .map(|choice| (choice, DisplayChoiceSource::System))
}

/// Saves `choice`, replacing only the same slot, and records the change.
pub fn set_display_choice_at(path: &Path, choice: &DisplayChoice) -> Result<(), String> {
    choice.validate()?;
    let mut file = load_display_presets_at(path)?;
    let slot = choice.slot();
    let previous = take_slot(&mut file, &slot);
    if previous.as_ref() == Some(choice) {
        file.choices.push(choice.clone());
        return Ok(());
    }
    file.choices.push(choice.clone());
    record(&mut file, slot, previous);
    write(path, file)
}

/// Forgets the choice in exactly this slot ("restore defaults"), recording
/// the change so it can be undone. Nothing to forget is not an error.
pub fn clear_display_choice_at(path: &Path, slot: &Slot) -> Result<(), String> {
    slot.validate()?;
    let mut file = load_display_presets_at(path)?;
    let previous = take_slot(&mut file, slot);
    if previous.is_none() {
        return Ok(());
    }
    record(&mut file, slot.clone(), previous);
    write(path, file)
}

/// Reverts the most recent change. Returns the slot it restored, or `None`
/// when there is nothing to undo.
pub fn undo_display_change_at(path: &Path) -> Result<Option<Slot>, String> {
    let mut file = load_display_presets_at(path)?;
    let Some(change) = file.history.pop() else {
        return Ok(None);
    };
    let _ = take_slot(&mut file, &change.slot);
    if let Some(previous) = change.previous {
        previous.validate()?;
        file.choices.push(previous);
    }
    write(path, file)?;
    Ok(Some(change.slot))
}

/// Whether Undo has anything to revert.
pub fn can_undo(file: &DisplayPresetsFile) -> bool {
    !file.history.is_empty()
}

fn take_slot(file: &mut DisplayPresetsFile, slot: &Slot) -> Option<DisplayChoice> {
    let index = file.choices.iter().position(|c| slot.holds(c))?;
    Some(file.choices.remove(index))
}

fn record(file: &mut DisplayPresetsFile, slot: Slot, previous: Option<DisplayChoice>) {
    file.history.push(DisplayChange { slot, previous });
    if file.history.len() > MAX_UNDO_STEPS {
        let excess = file.history.len() - MAX_UNDO_STEPS;
        file.history.drain(..excess);
    }
}

fn write(path: &Path, mut file: DisplayPresetsFile) -> Result<(), String> {
    file.version = FORMAT_VERSION;
    file.choices.sort_by(|left, right| {
        (
            &left.emulator,
            &left.platform_id,
            left.scope == DisplayChoiceScope::Game,
            &left.game_key,
        )
            .cmp(&(
                &right.emulator,
                &right.platform_id,
                right.scope == DisplayChoiceScope::Game,
                &right.game_key,
            ))
    });
    let mut text = serde_json::to_string_pretty(&file).map_err(|error| error.to_string())?;
    text.push('\n');
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(format!(
            "{} would exceed its size limit; restore some games to their default picture first",
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    crate::atomic_write_text(path, &text).map_err(|error| error.to_string())
}
