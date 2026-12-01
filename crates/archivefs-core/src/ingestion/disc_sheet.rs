//! A loose disc sheet (CUE or GDI) as one library entry, per disc system.
//!
//! The sheet is the entry and its tracks are companions, never games of their
//! own. The folder names the system; the sheet and every file it needs must
//! pass the strict parsers the launchers already use: each reference beside
//! the sheet, present, a regular file, whole sectors, and named by no other
//! sheet. Nothing is modified and no track content is read.
use super::gdi::{GdiError, data_track_from_descriptor, parse_gdi_descriptor};
use super::ps1_cue_disc::{
    DiscLayout, Ps1CueRefusal, inspect_cue_layout, is_gdi, reject_shared_companions,
};
use std::path::{Path, PathBuf};

/// The layout of `platform`'s discs, when loose CUE sheets of it are listed.
fn cue_layout(platform: &str) -> Option<DiscLayout> {
    match platform {
        "PSX" => Some(DiscLayout::PlayStation),
        "Saturn" | "Sega CD" => Some(DiscLayout::DataFirst),
        "PC Engine CD" => Some(DiscLayout::AnyData),
        "Dreamcast" => Some(DiscLayout::GdRom),
        _ => None,
    }
}

/// Whether `platform` lists loose sheets with this (lowercase) extension.
pub(crate) fn lists_sheet(platform: &str, extension: &str) -> bool {
    match extension {
        "cue" => cue_layout(platform).is_some(),
        "gdi" => platform == "Dreamcast",
        _ => false,
    }
}

/// The disc system the nearest named folder above `path` says, for callers
/// that have no library root at hand.
fn platform_above(path: &Path) -> Option<&'static str> {
    let folders: Vec<String> = path
        .parent()?
        .components()
        .rev()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    crate::platform::detect::nearest_platform_folder(&folders).map(|(platform, _)| platform.id)
}

/// The files the sheet at `path` needs, in order, or why it is not one whole
/// disc of `platform`.
pub(crate) fn inspect_disc_sheet(
    path: &Path,
    platform: &str,
) -> Result<Vec<PathBuf>, Ps1CueRefusal> {
    if is_gdi(path) {
        return inspect_gdi(path);
    }
    // A folder that names no listed system keeps the strictest rule.
    let layout = cue_layout(platform).unwrap_or(DiscLayout::PlayStation);
    let files = inspect_cue_layout(path, layout)?.companions;
    if layout == DiscLayout::GdRom {
        gd_rom_areas(path)?;
        // The same tracks kept as GDI and CUE are one game; the GDI, which
        // states where every track lies, is the entry.
        if let Some(gdi) = gdi_naming(path, &files) {
            return Err(Ps1CueRefusal::SharedCompanion(gdi));
        }
    }
    Ok(files)
}

/// Why a sheet that may be listed must not be handed to an emulator yet.
/// Flycast's readiness check proves a GDI's tracks, not a CUE's, so a
/// Dreamcast CUE is listed and checked but not offered for Play.
pub(crate) fn launch_withheld(path: &Path) -> Option<&'static str> {
    (!is_gdi(path) && platform_above(path) == Some("Dreamcast")).then_some(
        "Dreamcast CUE discs can be listed and checked but not played yet: Flycast's track check \
         covers GDI only",
    )
}

/// A GD-ROM's two areas, which a CUE states only in comments: tracks 1 and 2
/// in the single-density area, every later track in the high-density area.
/// Without them the sheet could be a CD-R copy, which is laid out differently.
fn gd_rom_areas(path: &Path) -> Result<(), Ps1CueRefusal> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| Ps1CueRefusal::Malformed(error.to_string()))?;
    let mut tracks = [0u32; 2];
    let mut marks = [0u32; 2];
    let mut high = false;
    let mut misplaced = false;
    for line in text.lines().map(str::trim) {
        match line {
            "REM SINGLE-DENSITY AREA" => {
                marks[0] += 1;
                misplaced |= high || tracks != [0, 0];
            }
            "REM HIGH-DENSITY AREA" => {
                marks[1] += 1;
                high = true;
            }
            _ if line.starts_with("REM SESSION") => misplaced = true,
            _ if line
                .get(..6)
                .is_some_and(|h| h.eq_ignore_ascii_case("TRACK ")) =>
            {
                tracks[usize::from(high)] += 1;
            }
            _ => {}
        }
    }
    if marks != [1, 1] || misplaced || tracks[0] != 2 || tracks[1] == 0 {
        return Err(Ps1CueRefusal::UnsupportedLayout(
            "it does not mark a Dreamcast GD-ROM's single- and high-density areas, so it may be \
             another kind of disc"
                .into(),
        ));
    }
    Ok(())
}

/// An accepted GDI beside `cue` that names any of `files`.
fn gdi_naming(cue: &Path, files: &[PathBuf]) -> Option<PathBuf> {
    std::fs::read_dir(cue.parent()?)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|sheet| {
            is_gdi(sheet)
                && inspect_gdi(sheet)
                    .is_ok_and(|named| named.iter().any(|file| files.contains(file)))
        })
}

/// Whether `path` is a track of a sheet beside it that `platform` lists as a
/// whole disc. A sheet that is not accepted claims nothing: hiding a file for
/// it would hide the game altogether.
pub(crate) fn is_listed_discs_track(path: &Path, platform: &str) -> bool {
    if !super::ps1_cue_disc::named_by_a_sheet(path) {
        return false;
    }
    let Some(Ok(entries)) = path.parent().map(std::fs::read_dir) else {
        return false;
    };
    entries.flatten().map(|entry| entry.path()).any(|sheet| {
        sheet
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| lists_sheet(platform, &e.to_ascii_lowercase()))
            && inspect_disc_sheet(&sheet, platform)
                .is_ok_and(|files| files.iter().any(|file| file == path))
    })
}

/// As [`inspect_disc_sheet`], for the system the folders above say.
pub fn inspect_listed_sheet(path: &Path) -> Result<Vec<PathBuf>, Ps1CueRefusal> {
    inspect_disc_sheet(path, platform_above(path).unwrap_or("PSX"))
}

/// Whether the folders above say this sheet is a PlayStation disc's (or say
/// nothing), which only DuckStation's own route launches.
pub(crate) fn play_station_rules(path: &Path) -> bool {
    !is_gdi(path)
        && platform_above(path)
            .and_then(cue_layout)
            .unwrap_or(DiscLayout::PlayStation)
            == DiscLayout::PlayStation
}

fn inspect_gdi(path: &Path) -> Result<Vec<PathBuf>, Ps1CueRefusal> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {}
        _ => {
            return Err(Ps1CueRefusal::Malformed(
                "the sheet is not a regular file".into(),
            ));
        }
    }
    let refuse = |e: GdiError| Ps1CueRefusal::Malformed(e.to_string());
    let disc = parse_gdi_descriptor(path).map_err(refuse)?;
    data_track_from_descriptor(&disc).map_err(refuse)?;
    let parent = path.parent().unwrap_or(Path::new(""));
    let mut files: Vec<PathBuf> = Vec::new();
    for track in &disc.tracks {
        let file = parent.join(&track.source_filename);
        if file.parent() != Some(parent) {
            return Err(Ps1CueRefusal::UnsafeCompanion(format!(
                "{} is not in the sheet's own folder",
                file.display()
            )));
        }
        if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file())
            || std::fs::canonicalize(&file).ok().as_deref() != Some(track.source_path.as_path())
        {
            return Err(Ps1CueRefusal::UnsafeCompanion(format!(
                "{} is not a regular file of its own",
                file.display()
            )));
        }
        let sector = u64::from(track.sector_size.bytes());
        let offset = u64::try_from(track.file_offset).unwrap_or(u64::MAX);
        if track.source_length_bytes <= offset
            || !(track.source_length_bytes - offset).is_multiple_of(sector)
        {
            return Err(Ps1CueRefusal::UnsupportedLayout(format!(
                "track {} is truncated or empty",
                track.number
            )));
        }
        if files.contains(&file) {
            return Err(Ps1CueRefusal::SharedCompanion(file));
        }
        files.push(file);
    }
    reject_shared_companions(path, &files)?;
    Ok(files)
}
