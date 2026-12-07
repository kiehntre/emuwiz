//! Amiga display choices applied at launch (APOLLO slice 1): aspect-ratio
//! correction, scaling, borders (overscan) and full screen.
//!
//! The choice is global and lives in Blue's existing settings file
//! (`gui-v2.json`, key [`GUI_PREFERENCES_KEY`]); Blue writes it and a launch
//! only reads it. Every field is optional: an unset field leaves whatever the
//! person's own emulator profile says. Nothing here writes an emulator
//! profile; the Amiberry ADF route applies the choice to its private scratch
//! configuration only.
//!
//! The Amiberry keys and values were checked against Amiberry 8.5.0 itself:
//! each is listed in the binary, and a scratch session loaded from a
//! configuration holding them saves them back unchanged (values equal to
//! Amiberry's own default are not saved back: `amiberry.gfx_correct_aspect=1`,
//! `amiberry.scaling_method=-1`, `amiberry.gfx_auto_crop=false` and
//! `gfx_overscanmode=overscan`).

use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The key holding these choices in Blue's settings file.
pub const GUI_PREFERENCES_KEY: &str = "amiga_display";
const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmigaScaling {
    /// The emulator picks.
    Automatic,
    /// Nearest-neighbour: sharp pixels.
    Sharp,
    /// Linear filtering: smooth.
    Smooth,
    /// Whole-number multiples only, sharp pixels.
    WholeMultiples,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmigaBorders {
    /// Crop the borders around the game picture automatically.
    Cropped,
    /// The picture area of a standard TV.
    TvStandard,
    /// The full overscan area, borders included.
    FullOverscan,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AmigaDisplaySettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspect_correction: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scaling: Option<AmigaScaling>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub borders: Option<AmigaBorders>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fullscreen: Option<bool>,
}

impl AmigaDisplaySettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The Amiberry 8.5.0 configuration lines for the choices that are set.
    pub fn amiberry_settings(&self) -> Vec<(&'static str, &'static str)> {
        let mut lines = Vec::new();
        if let Some(on) = self.aspect_correction {
            lines.push(("amiberry.gfx_correct_aspect", if on { "1" } else { "0" }));
        }
        match self.scaling {
            None => {}
            Some(AmigaScaling::Automatic) => lines.push(("amiberry.scaling_method", "-1")),
            Some(AmigaScaling::Sharp) => lines.push(("amiberry.scaling_method", "0")),
            Some(AmigaScaling::Smooth) => lines.push(("amiberry.scaling_method", "1")),
            Some(AmigaScaling::WholeMultiples) => {
                lines.push(("amiberry.scaling_method", "0"));
                lines.push(("gfx_filter_autoscale", "integer"));
            }
        }
        match self.borders {
            None => {}
            Some(AmigaBorders::Cropped) => lines.push(("amiberry.gfx_auto_crop", "true")),
            Some(AmigaBorders::TvStandard) => {
                lines.push(("amiberry.gfx_auto_crop", "false"));
                lines.push(("gfx_overscanmode", "tv_standard"));
            }
            Some(AmigaBorders::FullOverscan) => {
                lines.push(("amiberry.gfx_auto_crop", "false"));
                lines.push(("gfx_overscanmode", "overscan"));
            }
        }
        if let Some(on) = self.fullscreen {
            lines.push((
                "gfx_fullscreen_amiga",
                if on { "fullwindow" } else { "false" },
            ));
        }
        lines
    }
}

/// The saved choice from Blue's settings file. A missing, unreadable or
/// damaged file or entry means no choice: display settings never block a
/// launch, they only fall back to the person's own profile.
pub fn load_amiga_display_from(path: &Path) -> AmigaDisplaySettings {
    let Ok(file) = super::process_spawn::open_regular_file_nonblocking(path) else {
        return AmigaDisplaySettings::default();
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_SETTINGS_BYTES
    {
        return AmigaDisplaySettings::default();
    }
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|mut value| {
            value
                .get_mut(GUI_PREFERENCES_KEY)
                .map(serde_json::Value::take)
        })
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// [`load_amiga_display_from`] for Blue's settings file in the EmuWiz
/// configuration folder.
pub fn load_saved_amiga_display() -> AmigaDisplaySettings {
    crate::app_dirs::config_path(crate::app_dirs::GUI_PREFERENCES_FILE)
        .map(|path| load_amiga_display_from(&path))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_choices_write_nothing_and_each_choice_maps_to_checked_keys() {
        assert!(
            AmigaDisplaySettings::default()
                .amiberry_settings()
                .is_empty()
        );
        let all = AmigaDisplaySettings {
            aspect_correction: Some(false),
            scaling: Some(AmigaScaling::WholeMultiples),
            borders: Some(AmigaBorders::TvStandard),
            fullscreen: Some(true),
        };
        assert_eq!(
            all.amiberry_settings(),
            vec![
                ("amiberry.gfx_correct_aspect", "0"),
                ("amiberry.scaling_method", "0"),
                ("gfx_filter_autoscale", "integer"),
                ("amiberry.gfx_auto_crop", "false"),
                ("gfx_overscanmode", "tv_standard"),
                ("gfx_fullscreen_amiga", "fullwindow"),
            ]
        );
        let other = AmigaDisplaySettings {
            aspect_correction: Some(true),
            scaling: Some(AmigaScaling::Smooth),
            borders: Some(AmigaBorders::Cropped),
            fullscreen: Some(false),
        };
        assert_eq!(
            other.amiberry_settings(),
            vec![
                ("amiberry.gfx_correct_aspect", "1"),
                ("amiberry.scaling_method", "1"),
                ("amiberry.gfx_auto_crop", "true"),
                ("gfx_fullscreen_amiga", "false"),
            ]
        );
    }

    #[test]
    fn the_choice_is_read_from_blues_settings_and_damage_means_no_choice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gui-v2.json");
        assert!(load_amiga_display_from(&path).is_default());
        std::fs::write(
            &path,
            r#"{"route":"Home","amiga_display":{"scaling":"sharp","fullscreen":true}}"#,
        )
        .unwrap();
        assert_eq!(
            load_amiga_display_from(&path),
            AmigaDisplaySettings {
                scaling: Some(AmigaScaling::Sharp),
                fullscreen: Some(true),
                ..Default::default()
            }
        );
        std::fs::write(&path, r#"{"amiga_display":{"scaling":"huge"}}"#).unwrap();
        assert!(load_amiga_display_from(&path).is_default());
        std::fs::write(&path, "not json").unwrap();
        assert!(load_amiga_display_from(&path).is_default());
        let saved = serde_json::to_string(&AmigaDisplaySettings {
            borders: Some(AmigaBorders::FullOverscan),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(saved, r#"{"borders":"full_overscan"}"#);
    }
}
