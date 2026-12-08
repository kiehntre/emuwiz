//! The friendly picture styles. Each emulator adapter decides which of them
//! it can really show and how; a style is never offered where it cannot be.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualPreset {
    /// Sharp square pixels at the correct shape, exactly as the machine drew them.
    Original,
    /// Clean, sharp scaling without shimmering pixels; a good everyday choice.
    Balanced,
    /// Smoothed edges for a cleaner high-definition look.
    SmoothHd,
    /// Strong edge smoothing that suits bold cartoon-style artwork.
    CartoonHd,
    /// A curved-glass CRT television with scanlines and glow.
    ClassicCrt,
    /// Crisp pixels with light scanlines: retro, but clean on a modern screen.
    ModernRetro,
}

impl VisualPreset {
    pub const ALL: [VisualPreset; 6] = [
        VisualPreset::Original,
        VisualPreset::Balanced,
        VisualPreset::SmoothHd,
        VisualPreset::CartoonHd,
        VisualPreset::ClassicCrt,
        VisualPreset::ModernRetro,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VisualPreset::Original => "Original",
            VisualPreset::Balanced => "Balanced",
            VisualPreset::SmoothHd => "Smooth HD",
            VisualPreset::CartoonHd => "Cartoon HD",
            VisualPreset::ClassicCrt => "Classic CRT",
            VisualPreset::ModernRetro => "Modern Retro",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            VisualPreset::Original => {
                "Sharp square pixels at the correct shape, exactly as the machine drew them."
            }
            VisualPreset::Balanced => {
                "Sharp, even scaling without shimmering pixels. A good everyday choice."
            }
            VisualPreset::SmoothHd => "Smoothed edges for a cleaner, high-definition look.",
            VisualPreset::CartoonHd => {
                "Strong edge smoothing that suits bold, cartoon-style artwork."
            }
            VisualPreset::ClassicCrt => {
                "A curved CRT television screen with scanlines and glow, like the 1980s."
            }
            VisualPreset::ModernRetro => {
                "Crisp pixels with light scanlines: retro, but clean on a modern screen."
            }
        }
    }

    /// Stable text form, as stored.
    pub fn id(self) -> &'static str {
        match self {
            VisualPreset::Original => "original",
            VisualPreset::Balanced => "balanced",
            VisualPreset::SmoothHd => "smooth_hd",
            VisualPreset::CartoonHd => "cartoon_hd",
            VisualPreset::ClassicCrt => "classic_crt",
            VisualPreset::ModernRetro => "modern_retro",
        }
    }
}
