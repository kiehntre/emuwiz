//! Finds zips whose one game is also stored as a loose file. Read-only.
//!
//! Two steps. *Discovery* chooses pairs: the zip's own directory gives the size
//! and CRC-32 of its one file, and the CRC-32 the library has saved for a loose
//! cartridge image is looked up among them. A loose file without one is read
//! only when a zip of the same file name holds a file of the same size; any
//! other file of a matching size is reported as not compared, never read.
//! *Verification* reads both files of each pair in full with
//! [`compare_archive_with_loose`]: no match is reported without it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dat::archive::limits::{ArchiveLimits, MAX_ARCHIVE_LOGICAL_BYTES};
use crate::dat::archive::zip::ZipArchiveSource;
use crate::dat::archive::{ArchiveMemberSource, ArchiveRunBudget};
use crate::identity_source::hashing::{FileFingerprint, HashRefusal, hash_file};
use crate::ingestion::content_registry::{ContentKind, content_kind_for_extension};
use crate::job_progress::ProgressReporter;
use crate::safe_read::{TrustedRoots, open_bounded_read};

use super::archive_loose_duplicate::{
    ArchiveLooseOutcome, ArchiveLoosePair, ArchiveLooseResult, ListedFile, NameAgreement,
    compare_archive_with_loose, compare_names, potential_bytes,
};
use super::archive_loose_layout::{LayoutProblem, require_one_ordinary_file};
use super::duplicate_storage::{StorageClass, StorageMap, StorageRefusal};
use super::exact_duplicate::ScanCancelled;

/// One library file that may be compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLooseCandidate {
    pub path: PathBuf,
    /// The system the library lists it under, when it lists one.
    pub system: Option<String>,
    /// The size and CRC-32 a current saved check recorded for the whole file.
    /// They save a read when choosing pairs and are never part of a verdict.
    pub saved: Option<(u64, String)>,
}

impl ArchiveLooseCandidate {
    /// The saved CRC-32, when it is readable and was made of a file this size.
    pub(super) fn saved_crc32(&self, size: u64) -> Option<u32> {
        let (saved_size, crc32) = self.saved.as_ref()?;
        (*saved_size == size && crc32.len() == 8)
            .then(|| u32::from_str_radix(crc32, 16).ok())
            .flatten()
    }
}

/// Pairs compared for one size and CRC-32. Copies beyond it are counted, so a
/// folder of many copies of one file cannot make the check endless.
const MAX_PAIRS_PER_CONTENT: usize = 64;

/// Two copies that were read now and hold the same game, byte for byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLooseMatch {
    pub result: ArchiveLooseResult,
    pub archive_system: Option<String>,
    pub loose_system: Option<String>,
}

impl ArchiveLooseMatch {
    /// Same contents, same release name, same file type and the same known
    /// system. Every other match is shown but never counted as a possible saving.
    pub fn is_potentially_redundant(&self) -> bool {
        self.archive_system.is_some()
            && self.archive_system == self.loose_system
            && self.result.is_potentially_redundant()
    }
}

/// Why a pair was found and not compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotCompared {
    /// Only the size agrees: no CRC-32 is saved for the loose file.
    NoSavedChecksum,
    /// The size and CRC-32 agree; one game has very many copies.
    TooManyCopies,
}

/// A pair that may or may not hold the same game: nothing was proven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLooseUnverified {
    pub archive: PathBuf,
    pub loose: PathBuf,
    pub archive_system: Option<String>,
    pub loose_system: Option<String>,
    pub why: NotCompared,
}

/// A pair compared in full and not proven the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLooseUndecided {
    pub result: ArchiveLooseResult,
    pub archive_system: Option<String>,
    pub loose_system: Option<String>,
}

/// Pairs of one content whose names are looked at to choose among them.
const MAX_PAIRS_LOOKED_AT: usize = 16_384;

/// Unverified pairs listed at most, of each kind; all of them are counted.
const MAX_UNVERIFIED_LISTED: usize = 500;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveLooseScanReport {
    pub zips_examined: usize,
    pub loose_examined: usize,
    /// Zips opened to read their directory.
    pub zips_opened: usize,
    /// Loose files read in full to learn their CRC-32.
    pub loose_hashed: usize,
    /// Loose files of a zipped file's size that were not read, because nothing
    /// else suggests they are the same.
    pub no_saved_checksum: usize,
    /// Loose files of a zipped file's size with no usable saved CRC-32, and how
    /// many bytes they are. With one, each could be matched whatever its name.
    pub needs_checksum: Vec<PathBuf>,
    pub needs_checksum_bytes: u64,
    /// Pairs that were compared in full.
    pub compared: usize,
    /// Pairs left out because one game has very many copies.
    pub too_many_copies: usize,
    /// Zips that do not hold exactly one ordinary file.
    pub zips_with_other_contents: usize,
    /// Zips and loose files that could not be read, or changed meanwhile.
    pub unreadable: usize,
    /// Left alone: not on a disk of this computer, or a link.
    pub left_alone: usize,
    pub matches: Vec<ArchiveLooseMatch>,
    /// Compared pairs that were not proven the same.
    pub undecided: Vec<ArchiveLooseUndecided>,
    /// Pairs that were not compared; the counts above include the unlisted.
    pub unverified: Vec<ArchiveLooseUnverified>,
}

impl ArchiveLooseScanReport {
    /// Disk space of the zips, and of the loose files, of the matches that may
    /// be counted: one or the other, never both. Only of `system` when one is given.
    pub fn potential_bytes(&self, system: Option<&str>) -> (u64, u64) {
        potential_bytes(
            self.matches
                .iter()
                .filter(|found| found.is_potentially_redundant())
                .filter(|found| {
                    system.is_none_or(|one| found.archive_system.as_deref() == Some(one))
                })
                .map(|found| &found.result),
        )
    }
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

fn unverified(zip: &Listed, file: &Listed, why: NotCompared) -> ArchiveLooseUnverified {
    ArchiveLooseUnverified {
        archive: zip.candidate.path.clone(),
        loose: file.candidate.path.clone(),
        archive_system: zip.candidate.system.clone(),
        loose_system: file.candidate.system.clone(),
        why,
    }
}

fn extension(path: &Path) -> Option<String> {
    Some(path.extension()?.to_str()?.to_ascii_lowercase())
}

fn is_zip(path: &Path) -> bool {
    extension(path).as_deref() == Some("zip")
}

/// A disc image or a sheet needs files beside it, so one file is not the game.
fn is_cartridge(path: &Path) -> bool {
    extension(path)
        .is_some_and(|kind| content_kind_for_extension(&kind) == Some(ContentKind::RomCartridge))
}

enum ZipLook {
    One { size: u64, crc32: u32 },
    Other,
    Unreadable,
}

/// The size and CRC-32 the zip states for its one file. Nothing is decoded.
fn look_into_zip(path: &Path, cancel: &AtomicBool) -> ZipLook {
    let Ok(file) = open_bounded_read(path, &TrustedRoots::none()) else {
        return ZipLook::Unreadable;
    };
    let Ok(mut source) =
        ZipArchiveSource::from_safe_file(path, file, ArchiveLimits::default(), cancel)
    else {
        return ZipLook::Unreadable;
    };
    if source.member_count() != 1 {
        return ZipLook::Other;
    }
    let (file, info) = source.file_and_preflight();
    match require_one_ordinary_file(file, info) {
        Ok(()) => info
            .entries
            .first()
            .map_or(ZipLook::Other, |entry| ZipLook::One {
                size: entry.logical_size,
                crc32: entry.crc32,
            }),
        Err(LayoutProblem::NotOneFile(_)) => ZipLook::Other,
        Err(LayoutProblem::Unreadable(_)) => ZipLook::Unreadable,
    }
}

fn listed_now(path: &Path) -> Option<ListedFile> {
    let print = FileFingerprint::observe(path)?;
    Some(ListedFile {
        path: path.to_path_buf(),
        size_bytes: print.size_bytes,
        modified_unix_seconds: print.modified_unix_seconds?,
    })
}

/// A file as it was listed, and what it must still be when it is opened.
#[derive(Clone, Copy)]
struct Listed<'a> {
    candidate: &'a ArchiveLooseCandidate,
    object: (u64, u64),
    size: u64,
}

impl Listed<'_> {
    /// Looked at again immediately before a file is opened: a long check must
    /// notice a drive or a remote folder mounted over it since it was listed.
    fn is_still_here(&self, map: &StorageMap) -> bool {
        map.observe(&self.candidate.path).is_ok_and(|now| {
            now.class == StorageClass::Local
                && now.object() == self.object
                && now.size_bytes == self.size
        })
    }
}

/// Reports every zip and loose file among `candidates` that are proven to hold
/// the same game. Only files on a disk of this computer are opened.
pub fn scan_archive_loose_copies(
    candidates: &[ArchiveLooseCandidate],
    cancel: &AtomicBool,
    progress: &mut ProgressReporter<'_>,
) -> Result<ArchiveLooseScanReport, ScanCancelled> {
    scan_with_maps(&mut StorageMap::load, candidates, cancel, progress)
}

/// `map_now` gives the mount table as it is at that moment.
fn scan_with_maps(
    map_now: &mut dyn FnMut() -> StorageMap,
    candidates: &[ArchiveLooseCandidate],
    cancel: &AtomicBool,
    progress: &mut ProgressReporter<'_>,
) -> Result<ArchiveLooseScanReport, ScanCancelled> {
    let (pairs, mut report) = discover(map_now, candidates, cancel, progress)?;
    verify(map_now, pairs, &mut report, cancel, progress)?;
    Ok(report)
}

fn go_on(cancel: &AtomicBool) -> Result<(), ScanCancelled> {
    match cancel.load(Ordering::Relaxed) {
        true => Err(ScanCancelled),
        false => Ok(()),
    }
}

type Pairs<'a> = Vec<(Listed<'a>, Listed<'a>)>;

/// The pairs worth comparing. Proves nothing.
fn discover<'a>(
    map_now: &mut dyn FnMut() -> StorageMap,
    candidates: &'a [ArchiveLooseCandidate],
    cancel: &AtomicBool,
    progress: &mut ProgressReporter<'_>,
) -> Result<(Pairs<'a>, ArchiveLooseScanReport), ScanCancelled> {
    let mut report = ArchiveLooseScanReport::default();
    let mut seen = BTreeSet::new();
    let mut zips = Vec::new();
    let mut loose: BTreeMap<u64, Vec<Listed>> = BTreeMap::new();

    let total = candidates.len() as u64;
    progress.phase("Listing ZIPs and loose files", "files", Some(total));
    let map = map_now();
    for (position, candidate) in candidates.iter().enumerate() {
        go_on(cancel)?;
        progress.tick(position as u64);
        let zip = is_zip(&candidate.path);
        if !(zip || is_cartridge(&candidate.path)) || !seen.insert(&candidate.path) {
            continue;
        }
        match map.observe(&candidate.path) {
            Ok(storage) if storage.class == StorageClass::Local => {
                let listed = Listed {
                    candidate,
                    object: storage.object(),
                    size: storage.size_bytes,
                };
                if zip {
                    zips.push(listed);
                } else {
                    report.loose_examined += 1;
                    // An empty file is a placeholder, not a copy of a game.
                    if listed.size > 0 {
                        loose.entry(listed.size).or_default().push(listed);
                    }
                }
            }
            Err(StorageRefusal::NotRegular | StorageRefusal::Unreadable(_)) => {
                report.unreadable += 1;
            }
            _ => report.left_alone += 1,
        }
    }
    report.zips_examined = zips.len();
    if loose.is_empty() {
        return Ok((Vec::new(), report));
    }

    progress.phase("Looking into ZIPs", "ZIPs", Some(zips.len() as u64));
    let mut wanted: BTreeMap<(u64, u32), Vec<Listed>> = BTreeMap::new();
    for (position, zip) in zips.into_iter().enumerate() {
        go_on(cancel)?;
        progress.tick(position as u64);
        if !zip.is_still_here(&map_now()) {
            report.unreadable += 1;
            continue;
        }
        report.zips_opened += 1;
        match look_into_zip(&zip.candidate.path, cancel) {
            ZipLook::One { size, crc32 } if loose.contains_key(&size) => {
                wanted.entry((size, crc32)).or_default().push(zip);
            }
            ZipLook::One { .. } => {}
            ZipLook::Other => report.zips_with_other_contents += 1,
            // A stopped look is not an unreadable zip.
            ZipLook::Unreadable => {
                go_on(cancel)?;
                report.unreadable += 1;
            }
        }
    }

    let sizes: BTreeSet<u64> = wanted.keys().map(|(size, _)| *size).collect();
    let mut named: BTreeSet<(u64, String)> = BTreeSet::new();
    // One zip of each size and system, to show beside a file that is not read.
    let mut beside: BTreeMap<(u64, &Option<String>), Listed> = BTreeMap::new();
    for ((size, _), zips) in &wanted {
        for zip in zips {
            named.insert((*size, stem(&zip.candidate.path)));
            beside.entry((*size, &zip.candidate.system)).or_insert(*zip);
        }
    }
    let alike: Vec<Listed> = sizes
        .iter()
        .filter_map(|size| loose.get(size))
        .flatten()
        .copied()
        .collect();
    progress.phase("Checking loose files", "files", Some(alike.len() as u64));
    let mut found: BTreeMap<(u64, u32), Vec<Listed>> = BTreeMap::new();
    for (position, file) in alike.into_iter().enumerate() {
        go_on(cancel)?;
        progress.tick(position as u64);
        let path = &file.candidate.path;
        if file.candidate.saved_crc32(file.size).is_none() {
            report.needs_checksum.push(path.clone());
            report.needs_checksum_bytes += file.size;
        }
        let crc32 = match file.candidate.saved_crc32(file.size) {
            Some(saved) => Some(saved),
            // Many games share a size: that alone is no reason to read a file.
            None if !named.contains(&(file.size, stem(path))) => {
                report.no_saved_checksum += 1;
                if report.no_saved_checksum <= MAX_UNVERIFIED_LISTED
                    && let Some(zip) = beside.get(&(file.size, &file.candidate.system))
                {
                    let why = NotCompared::NoSavedChecksum;
                    report.unverified.push(unverified(zip, &file, why));
                }
                continue;
            }
            None if !file.is_still_here(&map_now()) => None,
            None => match hash_file(path, &TrustedRoots::none(), Some(cancel)) {
                Ok(hashes) => {
                    report.loose_hashed += 1;
                    u32::from_str_radix(&hashes.crc32, 16).ok()
                }
                Err(HashRefusal::Cancelled) => return Err(ScanCancelled),
                Err(_) => None,
            },
        };
        match crc32 {
            Some(crc32) if wanted.contains_key(&(file.size, crc32)) => {
                found.entry((file.size, crc32)).or_default().push(file);
            }
            Some(_) => {}
            None => report.unreadable += 1,
        }
    }

    let mut pairs = Vec::new();
    let mut unlisted_room = MAX_UNVERIFIED_LISTED;
    for (content, files) in &found {
        let zips = wanted.get(content).map_or(&[][..], Vec::as_slice);
        // Pairs that may be the same release first, when not all are compared.
        let (mut likely, mut rest) = (Vec::new(), Vec::new());
        let mut looked_at = 0;
        for zip in zips {
            go_on(cancel)?;
            for file in files {
                looked_at += 1;
                if likely.len() >= MAX_PAIRS_PER_CONTENT || looked_at > MAX_PAIRS_LOOKED_AT {
                    break;
                }
                let (a, b) = (zip.candidate, file.candidate);
                if a.system == b.system
                    && compare_names(&a.path, &b.path) == NameAgreement::SameName
                {
                    likely.push((*zip, *file));
                } else if rest.len() < MAX_PAIRS_PER_CONTENT * 2 {
                    rest.push((*zip, *file));
                }
            }
        }
        let mut chosen = likely;
        chosen.append(&mut rest);
        let left = chosen.split_off(chosen.len().min(MAX_PAIRS_PER_CONTENT));
        report.too_many_copies += zips.len().saturating_mul(files.len()) - chosen.len();
        for (zip, file) in left.iter().take(unlisted_room) {
            let why = NotCompared::TooManyCopies;
            report.unverified.push(unverified(zip, file, why));
        }
        unlisted_room = unlisted_room.saturating_sub(left.len());
        pairs.append(&mut chosen);
    }
    pairs.sort_by(|a, b| {
        (&a.0.candidate.path, &a.1.candidate.path).cmp(&(&b.0.candidate.path, &b.1.candidate.path))
    });

    Ok((pairs, report))
}

/// Reads both files of every pair in full.
fn verify(
    map_now: &mut dyn FnMut() -> StorageMap,
    pairs: Pairs<'_>,
    report: &mut ArchiveLooseScanReport,
    cancel: &AtomicBool,
    progress: &mut ProgressReporter<'_>,
) -> Result<(), ScanCancelled> {
    progress.phase("Comparing contents", "pairs", Some(pairs.len() as u64));
    for (position, (zip, file)) in pairs.into_iter().enumerate() {
        go_on(cancel)?;
        progress.tick(position as u64);
        let map = map_now();
        if !(zip.is_still_here(&map) && file.is_still_here(&map)) {
            report.unreadable += 1;
            continue;
        }
        let (Some(archive), Some(listed)) = (
            listed_now(&zip.candidate.path),
            listed_now(&file.candidate.path),
        ) else {
            report.unreadable += 1;
            continue;
        };
        let pair = ArchiveLoosePair {
            archive,
            loose: listed,
        };
        // Each zip has its own limits; a large library must not use up a shared
        // allowance and leave the last pairs unread.
        let mut budget = ArchiveRunBudget::new(MAX_ARCHIVE_LOGICAL_BYTES);
        let result =
            compare_archive_with_loose(&map, &pair, ArchiveLimits::default(), cancel, &mut budget);
        go_on(cancel)?;
        report.compared += 1;
        match result.outcome {
            ArchiveLooseOutcome::SameContents { .. } => report.matches.push(ArchiveLooseMatch {
                result,
                archive_system: zip.candidate.system.clone(),
                loose_system: file.candidate.system.clone(),
            }),
            _ => report.undecided.push(ArchiveLooseUndecided {
                result,
                archive_system: zip.candidate.system.clone(),
                loose_system: file.candidate.system.clone(),
            }),
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "archive_loose_scan_tests.rs"]
mod tests;
