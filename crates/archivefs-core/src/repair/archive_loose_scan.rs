//! Finds zips whose one game is also stored as a loose file. Read-only.
//!
//! The zip's own directory gives the size and CRC-32 of its one file; loose
//! cartridge images of that size and CRC-32 are then compared in full by
//! [`compare_archive_with_loose`]. Size, CRC-32 and saved hashes only choose
//! which pairs are compared: no match is reported without reading both files.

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
    fn saved_crc32(&self, size: u64) -> Option<u32> {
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveLooseScanReport {
    pub zips_examined: usize,
    pub loose_examined: usize,
    /// Loose files read in full to learn their CRC-32.
    pub loose_hashed: usize,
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
    /// Pairs that looked alike but were not proven the same.
    pub undecided: Vec<ArchiveLooseResult>,
}

impl ArchiveLooseScanReport {
    /// Disk space of the zips, and of the loose files, of the matches that may
    /// be counted: one or the other, never both.
    pub fn potential_bytes(&self) -> (u64, u64) {
        potential_bytes(
            self.matches
                .iter()
                .filter(|found| found.is_potentially_redundant())
                .map(|found| &found.result),
        )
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
    let go_on = || match cancel.load(Ordering::Relaxed) {
        true => Err(ScanCancelled),
        false => Ok(()),
    };
    let mut report = ArchiveLooseScanReport::default();
    let mut seen = BTreeSet::new();
    let mut zips = Vec::new();
    let mut loose: BTreeMap<u64, Vec<Listed>> = BTreeMap::new();

    let total = candidates.len() as u64;
    progress.phase("Listing ZIPs and loose files", "files", Some(total));
    let map = map_now();
    for (position, candidate) in candidates.iter().enumerate() {
        go_on()?;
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
        return Ok(report);
    }

    progress.phase("Looking into ZIPs", "ZIPs", Some(zips.len() as u64));
    let mut wanted: BTreeMap<(u64, u32), Vec<Listed>> = BTreeMap::new();
    for (position, zip) in zips.into_iter().enumerate() {
        go_on()?;
        progress.tick(position as u64);
        if !zip.is_still_here(&map_now()) {
            report.unreadable += 1;
            continue;
        }
        match look_into_zip(&zip.candidate.path, cancel) {
            ZipLook::One { size, crc32 } if loose.contains_key(&size) => {
                wanted.entry((size, crc32)).or_default().push(zip);
            }
            ZipLook::One { .. } => {}
            ZipLook::Other => report.zips_with_other_contents += 1,
            // A stopped look is not an unreadable zip.
            ZipLook::Unreadable => {
                go_on()?;
                report.unreadable += 1;
            }
        }
    }

    let sizes: BTreeSet<u64> = wanted.keys().map(|(size, _)| *size).collect();
    let alike: Vec<Listed> = sizes
        .iter()
        .filter_map(|size| loose.get(size))
        .flatten()
        .copied()
        .collect();
    progress.phase("Checking loose files", "files", Some(alike.len() as u64));
    let mut found: BTreeMap<(u64, u32), Vec<Listed>> = BTreeMap::new();
    for (position, file) in alike.into_iter().enumerate() {
        go_on()?;
        progress.tick(position as u64);
        let path = &file.candidate.path;
        let crc32 = match file.candidate.saved_crc32(file.size) {
            Some(saved) => Some(saved),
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
    for (content, files) in &found {
        let zips = wanted.get(content).map_or(&[][..], Vec::as_slice);
        let before = pairs.len();
        // Pairs that may be the same release first, when not all are compared.
        let alike = |zip: &Listed, file: &Listed| {
            let (zip, file) = (zip.candidate, file.candidate);
            zip.system == file.system
                && compare_names(&zip.path, &file.path) == NameAgreement::SameName
        };
        let all = || {
            zips.iter()
                .flat_map(|zip| files.iter().map(move |file| (*zip, *file)))
        };
        pairs.extend(
            all()
                .filter(|(zip, file)| alike(zip, file))
                .chain(all().filter(|(zip, file)| !alike(zip, file)))
                .take(MAX_PAIRS_PER_CONTENT),
        );
        report.too_many_copies += zips.len().saturating_mul(files.len()) - (pairs.len() - before);
    }
    pairs.sort_by(|a, b| {
        (&a.0.candidate.path, &a.1.candidate.path).cmp(&(&b.0.candidate.path, &b.1.candidate.path))
    });

    progress.phase("Comparing contents", "pairs", Some(pairs.len() as u64));
    for (position, (zip, file)) in pairs.into_iter().enumerate() {
        go_on()?;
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
        go_on()?;
        report.compared += 1;
        match result.outcome {
            ArchiveLooseOutcome::SameContents { .. } => report.matches.push(ArchiveLooseMatch {
                result,
                archive_system: zip.candidate.system.clone(),
                loose_system: file.candidate.system.clone(),
            }),
            _ => report.undecided.push(result),
        }
    }
    Ok(report)
}

#[cfg(test)]
#[path = "archive_loose_scan_tests.rs"]
mod tests;
