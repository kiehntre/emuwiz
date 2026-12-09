//! A game that an emulator or launcher already has installed, as the
//! Library sees it: who installed it, for which platform, its stable ID, and
//! whether it can be started. Nothing here is specific to one installer;
//! each installer's own inventory produces these records.
//!
//! The identity of an installed game is (installer, platform, stable ID),
//! never the folder it is installed in. The stable ID is what the
//! installation itself states (for a PS3 title, its title ID): evidence of
//! what is installed, not a verified catalogue identity.

use std::path::PathBuf;

/// Who installed the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InstallerKind {
    Rpcs3,
}

impl InstallerKind {
    /// The stored form: lower case, never shown.
    pub fn id(self) -> &'static str {
        match self {
            Self::Rpcs3 => "rpcs3",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "rpcs3" => Some(Self::Rpcs3),
            _ => None,
        }
    }

    /// The name the player knows it by.
    pub fn label(self) -> &'static str {
        match self {
            Self::Rpcs3 => "RPCS3",
        }
    }
}

/// What makes an installed game the same game across rescans and restarts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstalledGameIdentity {
    pub installer: InstallerKind,
    /// The Library's platform name (`PS3`).
    pub platform: String,
    /// What the installation states it is (a PS3 title ID).
    pub stable_id: String,
}

/// One installed game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledGameRecord {
    pub identity: InstalledGameIdentity,
    /// The installation's own title: display only.
    pub title: Option<String>,
    pub version: Option<String>,
    pub install_folder: PathBuf,
    /// `Err` is the plain reason it cannot be started.
    pub startable: Result<(), String>,
}

/// What one installer's game folder was found to hold, as the Library is
/// told about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledFolderReport {
    /// The folder the installer keeps its games in (for RPCS3,
    /// `<dev_hdd0>/game`).
    pub install_root: PathBuf,
    /// The folder was there and could be listed. When false, nothing is
    /// known: no game is added and none is taken to be gone.
    pub listed: bool,
    /// Every folder in it was looked at. When false, a game that is not in
    /// `records` is not taken to be gone.
    pub complete: bool,
    pub records: Vec<InstalledGameRecord>,
    /// Stable IDs (folder names) that are there but could not be judged.
    pub not_judged: Vec<String>,
}
