//! Which release of a game a save belongs to.
//!
//! A good checksum does not say which region wrote a save, and two regions
//! may keep the same value in different places. So a save of these games is
//! changed only once its release is known, that release was tried in a real
//! emulator, and the save's own bytes fit it. The release can come from the
//! game RetroArch ran or a library file of that name, from a ROM the person
//! picks, or from the person's own choice; a memory card names it itself.
//! None of those can overrule what the save itself shows.

use super::{FORMATS, SaveDocument, SaveFormat};
use crate::dat::library_identity_summary::DatVerificationState;
use crate::database::Database;
use crate::gb_header_evidence::parse_gb_header;
use crate::gba_header_evidence::parse_gba_header;
use crate::megadrive_header_evidence::parse_megadrive_header;
use crate::n64_byte_order::{detect_n64_byte_order, normalize_to_z64};
use crate::snes_header_evidence::best_snes_header_candidate;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// A save this release wrote itself was edited, and the game showed the
    /// new values in a real emulator.
    Verified,
    /// It showed the edited values of a save another release wrote; none of
    /// its own was tried.
    Loaded,
    /// Not tried itself, but documented to keep the same save layout as a
    /// release that was.
    SameLayout,
    /// Nothing is known to differ, but it was never tried.
    Untested,
    /// Known to keep its save in another way.
    Unsupported,
}

impl Support {
    pub fn label(self) -> &'static str {
        match self {
            Self::Verified => "tested",
            Self::Loaded => "compatible, own saves not tested",
            Self::SameLayout => "compatible, not tested",
            Self::Untested => "not tested",
            Self::Unsupported => "not supported",
        }
    }
}

/// How a ROM names itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RomId {
    /// Nintendo 64 or Game Boy Advance: the game code and revision.
    Cart(String, u8),
    /// SNES: the checksum in its header (the header has no game code).
    Snes(u16),
    /// Game Boy: the checksum of the whole game in its header, for the same
    /// reason.
    GameBoy(u16),
    /// Mega Drive: the serial, and that of the game locked on to it.
    MegaDrive(String, Option<String>),
}

impl std::fmt::Display for RomId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cart(code, revision) => write!(f, "{code}, revision {revision}"),
            Self::Snes(sum) => write!(f, "SNES checksum {sum:04X}"),
            Self::GameBoy(sum) => write!(f, "Game Boy checksum {sum:04X}"),
            Self::MegaDrive(serial, None) => write!(f, "{serial}"),
            Self::MegaDrive(serial, Some(other)) => write!(f, "{serial} with {other}"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Code {
    Cart(&'static str, u8),
    Snes(u16),
    GameBoy(u16),
    /// A game with another locked on.
    LockOn(&'static str, &'static str),
    /// The product code in a memory card's directory.
    Card(&'static str),
}

#[derive(Debug)]
pub struct Release {
    /// Stable within one game.
    pub id: &'static str,
    /// For example `Europe (Rev 1)`.
    pub name: &'static str,
    pub support: Support,
    pub(super) code: Code,
    /// Its name in the No-Intro catalogue.
    pub(super) catalogue: &'static str,
    /// Other ROMs (revisions, sister versions) of the same standing.
    pub(super) also: &'static [(Code, &'static str)],
    /// Whether the save's own bytes allow this release.
    pub(super) fits: fn(&[u8]) -> bool,
}

impl Release {
    /// The catalogue names of its ROMs that name themselves this way.
    fn names(&self, id: &RomId) -> Vec<&'static str> {
        std::iter::once((self.code, self.catalogue))
            .chain(self.also.iter().copied())
            .filter(|(code, _)| match (code, id) {
                (Code::Cart(code, revision), RomId::Cart(other, their)) => {
                    code == other && revision == their
                }
                (Code::Snes(sum), RomId::Snes(other))
                | (Code::GameBoy(sum), RomId::GameBoy(other)) => sum == other,
                (Code::LockOn(base, top), RomId::MegaDrive(serial, Some(other))) => {
                    base == serial && top == other
                }
                _ => false,
            })
            .map(|(_, name)| name)
            .collect()
    }

    fn has(&self, id: &RomId) -> bool {
        !self.names(id).is_empty()
    }
}

const fn release(
    id: &'static str,
    name: &'static str,
    code: Code,
    catalogue: &'static str,
    support: Support,
) -> Release {
    Release {
        id,
        name,
        support,
        code,
        catalogue,
        also: &[],
        fits: |_| true,
    }
}

pub(super) const fn tested(
    id: &'static str,
    name: &'static str,
    code: Code,
    catalogue: &'static str,
) -> Release {
    release(id, name, code, catalogue, Support::Verified)
}

pub(super) const fn loaded(
    id: &'static str,
    name: &'static str,
    code: Code,
    catalogue: &'static str,
) -> Release {
    release(id, name, code, catalogue, Support::Loaded)
}

pub(super) const fn same_layout(
    id: &'static str,
    name: &'static str,
    code: Code,
    catalogue: &'static str,
) -> Release {
    release(id, name, code, catalogue, Support::SameLayout)
}

pub(super) const fn untested(
    id: &'static str,
    name: &'static str,
    code: Code,
    catalogue: &'static str,
) -> Release {
    release(id, name, code, catalogue, Support::Untested)
}

pub(super) const fn unsupported(
    id: &'static str,
    name: &'static str,
    code: Code,
    catalogue: &'static str,
) -> Release {
    release(id, name, code, catalogue, Support::Unsupported)
}

impl Release {
    pub(super) const fn when(mut self, fits: fn(&[u8]) -> bool) -> Self {
        self.fits = fits;
        self
    }

    pub(super) const fn also(mut self, also: &'static [(Code, &'static str)]) -> Self {
        self.also = also;
        self
    }
}

/// How the release became known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// The game RetroArch ran, or a library file of the save's name.
    /// `verified`: the library checked the file against a catalogue.
    Automatic { file: PathBuf, verified: bool },
    /// Chosen by the person.
    Manual,
    /// Read from a ROM the person picked.
    Rom(PathBuf),
    /// Written in the save itself.
    Save,
}

#[derive(Debug, Clone)]
pub struct Identified {
    pub release: &'static Release,
    pub route: Route,
}

impl Identified {
    /// How it is known, for display.
    pub fn how(&self) -> String {
        let name = |file: &Path| {
            let name = file.file_name().unwrap_or(file.as_os_str());
            name.to_string_lossy().into_owned()
        };
        match &self.route {
            Route::Automatic {
                file,
                verified: true,
            } => format!("from {}, verified in your library", name(file)),
            Route::Automatic { file, .. } => format!("from the header of {}", name(file)),
            Route::Manual => "chosen by you".into(),
            Route::Save => "named on the memory card itself".into(),
            Route::Rom(file) => format!("from the header of {}", name(file)),
        }
    }
}

/// Whether a save may be changed, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    pub can_edit: bool,
    /// Whether the named values can be relied on at all.
    pub values_known: bool,
    pub text: String,
}

/// `fits` says whether the save's bytes allow a release.
pub(super) fn standing(
    releases: &'static [Release],
    identified: Option<&Identified>,
    fits: impl Fn(&Release) -> bool,
) -> Standing {
    let refuse = |values_known, text: String| Standing {
        can_edit: false,
        values_known,
        text,
    };
    // Another layout these bytes would also pass for.
    let rival = releases
        .iter()
        .find(|other| other.support == Support::Unsupported && fits(other));
    if let Some(rival) = rival {
        return refuse(
            false,
            format!(
                "This save could also be from the {} release, which keeps its values in other \
                 places, and nothing in the save tells them apart. EmuWiz will not edit it.",
                rival.name
            ),
        );
    }
    let Some(Identified { release, .. }) = identified else {
        return refuse(
            true,
            "EmuWiz does not know which release of the game wrote this save. Choose it below, or \
             pick the ROM. Until then the values are shown but cannot be changed."
                .into(),
        );
    };
    if !fits(release) {
        return refuse(
            false,
            format!(
                "The save itself is not what the {} release writes, so EmuWiz will not edit it as \
                 one. Choose another release if this one is wrong.",
                release.name
            ),
        );
    }
    match release.support {
        Support::Verified => Standing {
            can_edit: true,
            values_known: true,
            text: format!(
                "{}: editing was tested with a save this release wrote, in a real emulator.",
                release.name
            ),
        },
        Support::Loaded => Standing {
            can_edit: true,
            values_known: true,
            text: format!(
                "{}: it showed the edited values of another release's save, but no save of its \
                 own was tested. Save an edited copy and try it in the game first.",
                release.name
            ),
        },
        Support::SameLayout => Standing {
            can_edit: true,
            values_known: true,
            text: format!(
                "{}: not tried itself, but it keeps the same save as a release that was tested. \
                 Save an edited copy and try it in the game first.",
                release.name
            ),
        },
        Support::Untested => refuse(
            true,
            format!(
                "Editing has not been tested with the {} release, so the values are shown but \
                 cannot be changed.",
                release.name
            ),
        ),
        Support::Unsupported => refuse(
            false,
            format!(
                "The {} release keeps its values in other places, which EmuWiz does not support.",
                release.name
            ),
        ),
    }
}

/// Enough for the header of every game here (SNES headers end at 0xFFE0, after
/// a copier header of 0x200).
const HEADER_BYTES: u64 = 0x1_0200;
/// Where a game locked on to a Mega Drive cartridge starts.
const LOCKED_ON: usize = 0x20_0000;
pub const ROM_ENDINGS: [&str; 10] = [
    "z64", "v64", "n64", "gba", "sfc", "smc", "gb", "gbc", "md", "gen",
];

fn ending(path: &Path) -> String {
    let ending = path.extension().unwrap_or_default();
    ending.to_string_lossy().to_ascii_lowercase()
}

/// Reads how a ROM (or the only ROM in a ZIP) names itself. `asked`: the
/// person picked this file, so an unusual ZIP may be searched in full.
pub fn read_rom(path: &Path, asked: bool) -> Result<RomId, String> {
    // Never waits for a writer, should this be a pipe.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(format!("{} is not a file", path.display()));
    }
    let (bytes, size, kind) = if ending(path) == "zip" {
        let zip = |error: zip::result::ZipError| format!("{}: {error}", path.display());
        let mut archive = if asked {
            crate::zip_open::open_zip_for_use(file)
        } else {
            crate::zip_open::open_zip(file)
        }
        .map_err(zip)?;
        // Every name counts, whether or not that member can be unpacked.
        let mut roms: Vec<(usize, String)> = Vec::new();
        for index in 0..archive.len() {
            let member = archive.by_index_raw(index).map_err(zip)?;
            let name = crate::zip_member_name::owned(member.name())
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let kind = ending(Path::new(&name));
            if ROM_ENDINGS.contains(&kind.as_str()) {
                roms.push((index, kind));
            }
        }
        let [(index, kind)] = roms.as_slice() else {
            return Err("the ZIP does not hold exactly one ROM".into());
        };
        let member = archive.by_index(*index).map_err(zip)?;
        let size = member.size();
        (head(member, kind)?, size, kind.clone())
    } else {
        let size = file.metadata().map_or(0, |metadata| metadata.len());
        let kind = ending(path);
        (head(file, &kind)?, size, kind)
    };
    let unknown = || "its header could not be read as a game of this system".to_string();
    match kind.as_str() {
        "gba" => {
            let header = parse_gba_header(&bytes).ok_or_else(unknown)?;
            if !header.fixed_value_valid || !header.complement_check_valid {
                return Err(unknown());
            }
            Ok(RomId::Cart(header.game_code, header.software_version))
        }
        "z64" | "v64" | "n64" => {
            let first = bytes.get(..0x40).ok_or_else(unknown)?;
            let order = detect_n64_byte_order(first).ok_or_else(unknown)?;
            let header = normalize_to_z64(first, order).map_err(|_| unknown())?.bytes;
            let code = std::str::from_utf8(&header[0x3B..0x3F]).map_err(|_| unknown())?;
            Ok(RomId::Cart(code.to_string(), header[0x3F]))
        }
        "sfc" | "smc" => {
            let copier = if size % 0x8000 == 0x200 { 0x200 } else { 0 };
            let rom = bytes.get(copier..).ok_or_else(unknown)?;
            let header = best_snes_header_candidate(rom).ok_or_else(unknown)?;
            Ok(RomId::Snes(header.checksum))
        }
        "gb" | "gbc" => {
            let header = parse_gb_header(&bytes).ok_or_else(unknown)?;
            if !header.logo_valid || !header.header_checksum_valid {
                return Err(unknown());
            }
            Ok(RomId::GameBoy(header.global_checksum))
        }
        "md" | "gen" => {
            let serial = |at: usize| {
                let header = parse_megadrive_header(bytes.get(at..)?)?;
                header
                    .console_name_recognized
                    .then(|| header.serial_number.trim().to_string())
            };
            let own = serial(0).ok_or_else(unknown)?;
            Ok(RomId::MegaDrive(own, serial(LOCKED_ON)))
        }
        _ => Err(format!(
            "pick a ZIP or a file ending in {}",
            ROM_ENDINGS.join(", ")
        )),
    }
}

fn head(reader: impl Read, kind: &str) -> Result<Vec<u8>, String> {
    let limit = match kind {
        "md" | "gen" => LOCKED_ON as u64 + HEADER_BYTES,
        _ => HEADER_BYTES,
    };
    let mut bytes = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

/// The game a ROM is a known release of.
fn known(id: &RomId) -> Option<&'static dyn SaveFormat> {
    FORMATS
        .into_iter()
        .find(|format| format.releases().iter().any(|release| release.has(id)))
}

/// The release of `document`'s game that a ROM names.
pub(super) fn release_of(document: &SaveDocument, id: &RomId) -> Result<&'static Release, String> {
    if let Some(release) = document.releases().iter().find(|release| release.has(id)) {
        return Ok(release);
    }
    Err(match known(id) {
        Some(format) => format!("that is {}, another game", format.info().game),
        None => format!("EmuWiz knows no release of this game with that header ({id})"),
    })
}

/// The release named by a ROM the person picked, in the library or not.
pub fn from_rom(document: &SaveDocument, rom: &Path) -> Result<Identified, String> {
    let release = release_of(document, &read_rom(rom, true)?)?;
    Ok(Identified {
        release,
        route: Route::Rom(rom.to_path_buf()),
    })
}

/// The release chosen by the person.
pub fn chosen(document: &SaveDocument, id: &str) -> Option<Identified> {
    let release = document.releases().iter().find(|other| other.id == id)?;
    Some(Identified {
        release,
        route: Route::Manual,
    })
}

/// Why a file does not settle the release.
enum Unsettled {
    /// It is not a ROM of this game at all.
    Elsewhere(String),
    /// It may be a ROM of this game, of a release EmuWiz cannot name.
    Doubt(String),
}

/// The release of one file, and whether the library verified that file.
fn of_file(
    document: &SaveDocument,
    file: &Path,
    database: Option<&Database>,
) -> Result<(&'static Release, bool), Unsettled> {
    let id = read_rom(file, false).map_err(Unsettled::Elsewhere)?;
    let release = release_of(document, &id).map_err(|why| {
        if known(&id).is_some() {
            Unsettled::Elsewhere(why)
        } else {
            Unsettled::Doubt(why)
        }
    })?;
    let names = release.names(&id);
    let identities = database
        .and_then(|database| {
            let id = database.find_archive_id_by_absolute_path(file).ok()??;
            database.library_dat_identities_for_item(id).ok()
        })
        .unwrap_or_default();
    let mut verified = false;
    for identity in &identities {
        let matched = matches!(
            identity.verification_state,
            DatVerificationState::VerifiedSingleMatch { .. }
        );
        let Some(name) = identity
            .canonical
            .canonical_dat_name
            .as_deref()
            .filter(|_| matched)
        else {
            continue;
        };
        if !names.contains(&name) {
            return Err(Unsettled::Doubt(format!(
                "your library calls it {name}, which does not match its header ({})",
                release.name
            )));
        }
        verified = true;
    }
    Ok((release, verified))
}

/// What could be found out without asking.
#[derive(Debug, Default)]
pub struct Automatic {
    pub identified: Option<Identified>,
    /// Why not, when there was something to go on.
    pub note: Option<String>,
}

/// Looks at the one game RetroArch's history gives this save, or else at
/// library files with the save's name. Only headers are read.
pub fn automatic(
    document: &SaveDocument,
    save: &Path,
    played: Option<&Path>,
    database: Option<&Path>,
) -> Automatic {
    if document.named_by_save() {
        return Automatic::default();
    }
    let database = database.and_then(|path| Database::open_read_only(path).ok());
    let files = match played {
        Some(file) => vec![file.to_path_buf()],
        None => save
            .file_stem()
            .and_then(|stem| stem.to_str())
            .zip(database.as_ref())
            .and_then(|(stem, database)| database.present_archive_paths_named_after(stem).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|file| file.file_stem() == save.file_stem())
            .collect(),
    };
    let mut found: BTreeMap<&str, Identified> = BTreeMap::new();
    let (mut note, mut doubt) = (None, None);
    for file in files {
        match of_file(document, &file, database.as_ref()) {
            Ok((release, verified)) => {
                let route = Route::Automatic { file, verified };
                let entry = found.entry(release.id);
                let better = Identified { release, route };
                entry
                    .and_modify(|old| {
                        if verified {
                            *old = better.clone();
                        }
                    })
                    .or_insert(better);
            }
            Err(Unsettled::Elsewhere(why)) => note = Some(format!("{}: {why}", file.display())),
            Err(Unsettled::Doubt(why)) => doubt = Some(format!("{}: {why}", file.display())),
        }
    }
    if doubt.is_some() {
        return Automatic {
            identified: None,
            note: doubt,
        };
    }
    let mut found = found.into_values();
    match (found.next(), found.next()) {
        (Some(one), None) => Automatic {
            identified: Some(one),
            note: None,
        },
        (Some(one), Some(two)) => Automatic {
            identified: None,
            note: Some(format!(
                "more than one release has this name ({}, {})",
                one.release.name, two.release.name
            )),
        },
        _ => Automatic {
            identified: None,
            note,
        },
    }
}
