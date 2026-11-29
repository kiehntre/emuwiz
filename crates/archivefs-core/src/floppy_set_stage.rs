//! Which floppy images inside an archive make up one home-computer game.
//!
//! These systems save into their disks, so a set is only ever played from a
//! persistent copy (`launch::game_working_copy`). Selection reads names and
//! sizes alone. A set is refused, never trimmed, when a file in it is not a
//! disk image of the system, a disk or the set is too large, or the disks do
//! not all name one game. The one exception is a folder named `alts`: the
//! Neo Kobe collections keep spare dumps of the same disks there, and the
//! main dump beside it is the one taken.

use std::path::{Component, Path};
use std::sync::atomic::AtomicBool;

use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::sevenz::SevenZArchiveSource;
use crate::safe_read::TrustedRoots;
use crate::zip_floppy_set::{
    MAX_FLOPPY_DISK_BYTES, MAX_FLOPPY_DISKS, MAX_FLOPPY_SET_BYTES, boot_order,
};

pub const X68000: &str = "Sharp X68000";
pub const PC_8801: &str = "NEC PC-8801";

/// The disk image formats a zipped game of this system is staged for.
pub fn formats(platform_id: &str) -> Option<&'static [&'static str]> {
    match platform_id {
        // Formats both the platform registry and the PX68k core know.
        X68000 => Some(&["hdm", "xdf", "dim"]),
        PC_8801 => Some(&["d88"]),
        _ => None,
    }
}

/// Whether `path` is an archive whose disks would be staged for `platform_id`.
pub fn is_request(path: &Path, platform_id: &str) -> bool {
    formats(platform_id).is_some()
        && path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            e.eq_ignore_ascii_case("zip")
                || (platform_id == PC_8801 && e.eq_ignore_ascii_case("7z"))
        })
}

/// Whether `path` is a 7z archive.
pub(crate) fn is_7z(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("7z"))
}

/// Opens a 7z under the same limits as every other 7z EmuWiz reads.
pub(crate) fn open_7z(path: &Path) -> Result<SevenZArchiveSource, String> {
    let parent = path
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .ok_or("the archive's folder could not be opened")?;
    SevenZArchiveSource::open(
        path,
        &TrustedRoots::from_paths([parent]),
        ArchiveLimits::default(),
        &AtomicBool::new(false),
    )
    .map_err(|error| format!("the 7z archive could not be read safely: {error:?}"))
}

/// [`select`] over a 7z's own directory.
pub(crate) fn select_7z(
    archive: &SevenZArchiveSource,
    platform_id: &str,
) -> Result<Vec<(usize, &'static str)>, String> {
    let entries: Vec<(&str, u64)> = archive.member_metadata().collect();
    if entries.iter().any(|(name, _)| {
        name.contains(['\\', '\0', ':'])
            || !Path::new(name)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    }) {
        return Err("it holds a file with an unsafe name".into());
    }
    select(&entries, platform_id)
}

/// Drops trailing `{...}` and `[...]` notes, which follow the disk label.
fn without_notes(mut stem: &str) -> &str {
    loop {
        let trimmed = stem.trim_end();
        let open = match trimmed.as_bytes().last() {
            Some(b'}') => trimmed.rfind(" {"),
            Some(b']') => trimmed.rfind(" ["),
            _ => None,
        };
        match open {
            Some(at) if at > 0 => stem = &trimmed[..at],
            _ => return trimmed,
        }
    }
}

fn is_user_disk(stem: &str) -> bool {
    stem.rsplit_once(" (").is_some_and(|(_, label)| {
        label
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case("user") || word.eq_ignore_ascii_case("save"))
    })
}

/// The set's members in drive order, as indexes into `entries`, given as
/// `(name, size)`.
pub(crate) fn select(
    entries: &[(&str, u64)],
    platform_id: &str,
) -> Result<Vec<(usize, &'static str)>, String> {
    let formats = formats(platform_id).ok_or("this system's disks are not staged")?;
    let mut disks = Vec::new();
    let mut stems = Vec::new();
    let mut total = 0u64;
    for (index, (name, size)) in entries.iter().enumerate() {
        let path = Path::new(name);
        let spare = path.parent().is_some_and(|folder| {
            folder
                .components()
                .any(|part| part.as_os_str().eq_ignore_ascii_case("alts"))
        });
        if spare {
            continue;
        }
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let (Some(format), Some(stem)) = (
            formats
                .iter()
                .copied()
                .find(|format| format.eq_ignore_ascii_case(extension)),
            path.file_stem().and_then(|s| s.to_str()),
        ) else {
            return Err(
                "it holds a file that is not a disk image of this system; nothing was selected"
                    .into(),
            );
        };
        if *size == 0 || *size > MAX_FLOPPY_DISK_BYTES {
            return Err("one of its disk images is empty or too large".into());
        }
        total = total.saturating_add(*size);
        disks.push((index, format));
        stems.push(without_notes(stem));
    }
    if disks.is_empty() {
        return Err("it holds no disk image of this system".into());
    }
    if disks.len() > MAX_FLOPPY_DISKS || total > MAX_FLOPPY_SET_BYTES {
        return Err("it holds more disks than one game may have".into());
    }
    let order = boot_order(&stems)
        .ok_or("its disks do not all name the same game (or repeat a disk); none was selected")?;
    let mut distinct = stems.clone();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() != stems.len() {
        return Err("two of its disks have the same name; none was selected".into());
    }
    let mut order = order;
    // A PC-8801 game asks for its user disk in drive 2 and writes to whatever
    // is there, which must not be one of its program disks.
    if platform_id == PC_8801
        && let Some(at) = order.iter().position(|&disk| is_user_disk(stems[disk]))
        && at > 1
    {
        let user = order.remove(at);
        order.insert(1, user);
    }
    Ok(order.into_iter().map(|at| disks[at]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick<'a>(names: &[&'a str]) -> Result<Vec<&'a str>, String> {
        let entries: Vec<(&str, u64)> = names.iter().map(|n| (*n, 1_261_568)).collect();
        select(&entries, X68000).map(|set| set.into_iter().map(|(index, _)| names[index]).collect())
    }

    #[test]
    fn one_game_s_disks_are_ordered_and_spare_dumps_left_out() {
        assert_eq!(
            pick(&[
                "alts/Ys (Disk B) [Alt 1].hdm",
                "Ys (Disk B).hdm",
                "Ys (Disk A).hdm",
            ])
            .unwrap(),
            ["Ys (Disk A).hdm", "Ys (Disk B).hdm"]
        );
        assert_eq!(
            pick(&["DM (User disk).hdm", "DM (Game disk).hdm"]).unwrap(),
            ["DM (Game disk).hdm", "DM (User disk).hdm"]
        );
        assert_eq!(
            pick(&["G [Set 1] (Disk B) {V2 mode}.XDF", "G [Set 1] (Disk A).xdf"]).unwrap()[0],
            "G [Set 1] (Disk A).xdf"
        );
        assert_eq!(pick(&["Solo [FD].dim"]).unwrap(), ["Solo [FD].dim"]);
    }

    #[test]
    fn a_pc8801_user_disk_goes_in_the_second_drive() {
        let names = ["Ys (Disk A).d88", "Ys (Disk B).d88", "Ys (User disk).d88"];
        let entries: Vec<(&str, u64)> = names.iter().map(|n| (*n, 348_848)).collect();
        let order: Vec<usize> = select(&entries, PC_8801)
            .unwrap()
            .into_iter()
            .map(|(index, _)| index)
            .collect();
        assert_eq!(order, [0, 2, 1]);
    }

    #[test]
    fn anything_else_is_refused() {
        assert!(pick(&[]).is_err());
        assert!(pick(&["alts/Only (Disk A).hdm"]).is_err());
        assert!(pick(&["Game (Disk 1).hdm", "readme.txt"]).is_err());
        assert!(pick(&["One (Disk 1).hdm", "Two (Disk 2).hdm"]).is_err());
        assert!(pick(&["G (Disk A) [a].hdm", "G (Disk A) [b].hdm"]).is_err());
        assert!(pick(&["Game.hdf"]).is_err());
        assert!(select(&[("Game.hdm", MAX_FLOPPY_DISK_BYTES + 1)], X68000).is_err());
        assert!(!is_request(Path::new("/r/g.zip"), "Amiga"));
        assert!(!is_request(Path::new("/r/g.hdm"), X68000));
        assert!(!is_request(Path::new("/r/g.7z"), X68000));
        assert!(is_request(Path::new("/r/g.7z"), PC_8801));
    }
}
