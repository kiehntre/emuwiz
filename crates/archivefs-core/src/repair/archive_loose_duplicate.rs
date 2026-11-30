//! Read-only comparison of one zip's uncompressed contents with one loose file.
//!
//! The zip itself is never compared with the loose file: its single member is
//! decoded and hashed, and the loose file is hashed in full, both freshly.
//! Saved hashes only choose which pairs to compare. A result is a report and
//! nothing else: no copy is preferred, moved or deleted here, and a pair whose
//! release labels differ is kept apart even when the bytes agree.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::member_path::check_member_name;
use crate::dat::archive::zip::ZipArchiveSource;
use crate::dat::archive::{
    ArchiveMemberSource, ArchiveMemberStatus, ArchivePassCompletion, ArchivePassStopReason,
    ArchiveRunBudget,
};
use crate::identity_source::hashing::FileFingerprint;
use crate::safe_read::TrustedRoots;

use super::duplicate_storage::{FileStorage, StorageClass, StorageMap};
use super::exact_duplicate::{hash_full_file_sha256_bound, without_copy_marker};

/// What the candidate list recorded for a file. Any difference now means the
/// pair is no longer the one that was listed, and nothing is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedFile {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified_unix_seconds: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLoosePair {
    pub archive: ListedFile,
    pub loose: ListedFile,
}

/// How the two file names describe the release. Labels are the bracketed parts
/// of a name: region, language, revision, translation, disc and so on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NameAgreement {
    SameName,
    /// Same title, different labels, for example another region.
    DifferentLabels,
    DifferentTitle,
}

/// Why a pair was not decided either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnresolvedKind {
    /// Missing, not the listed size or time, or changed during the check.
    Changed,
    /// Not a regular file on local storage.
    Storage,
    /// Not exactly one ordinary member.
    AmbiguousMembers,
    /// Unreadable, corrupt, encrypted, unsupported or over a limit.
    ReadError,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveLooseOutcome {
    /// Every content byte of both files was read now and agrees.
    SameContents { sha256: String, size_bytes: u64 },
    Differs {
        archive_sha256: String,
        archive_bytes: u64,
        loose_sha256: String,
        loose_bytes: u64,
    },
    Unresolved {
        kind: UnresolvedKind,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLooseResult {
    pub pair: ArchiveLoosePair,
    pub names: NameAgreement,
    /// The sole member's name, once known.
    pub member: Option<String>,
    /// Storage of the zip and of the loose file, as observed before reading.
    pub storage: Option<(FileStorage, FileStorage)>,
    pub outcome: ArchiveLooseOutcome,
}

impl ArchiveLooseResult {
    /// Same contents under the same release name. Only these may be counted as
    /// potentially redundant.
    pub fn is_potentially_redundant(&self) -> bool {
        matches!(self.outcome, ArchiveLooseOutcome::SameContents { .. })
            && self.names == NameAgreement::SameName
    }
}

pub fn compare_names(archive: &Path, loose: &Path) -> NameAgreement {
    let stem = |path: &Path| {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        without_copy_marker(&stem).unwrap_or(&stem).to_lowercase()
    };
    let (a, b) = (stem(archive), stem(loose));
    if a == b {
        return NameAgreement::SameName;
    }
    let ((title_a, labels_a), (title_b, labels_b)) = (split_labels(&a), split_labels(&b));
    if title_a == title_b && labels_a != labels_b {
        NameAgreement::DifferentLabels
    } else {
        NameAgreement::DifferentTitle
    }
}

/// The title, and everything from the first bracket on.
fn split_labels(stem: &str) -> (&str, &str) {
    let cut = stem.find(['(', '[']).unwrap_or(stem.len());
    (stem[..cut].trim_end(), &stem[cut..])
}

struct Stop(UnresolvedKind, String);

/// The listed file as it is now, refusing anything that is not it.
fn observe(map: &StorageMap, listed: &ListedFile) -> Result<(FileStorage, FileFingerprint), Stop> {
    let shown = listed.path.display();
    let storage = map
        .observe(&listed.path)
        .map_err(|refusal| Stop(UnresolvedKind::Storage, format!("'{shown}' {refusal}")))?;
    if storage.class != StorageClass::Local {
        return Err(Stop(
            UnresolvedKind::Storage,
            format!("'{shown}' is {}", storage.class.label()),
        ));
    }
    let print = FileFingerprint::observe(&listed.path).ok_or_else(|| {
        Stop(
            UnresolvedKind::Changed,
            format!("'{shown}' could not be observed"),
        )
    })?;
    if print.size_bytes != listed.size_bytes
        || print.modified_unix_seconds != Some(listed.modified_unix_seconds)
    {
        return Err(Stop(
            UnresolvedKind::Changed,
            format!("'{shown}' is not the size or time it was listed with"),
        ));
    }
    Ok((storage, print))
}

/// Compares one pair. Opens nothing until both files are the listed regular
/// files on local storage, and trusts no result if either is different after.
pub fn compare_archive_with_loose(
    map: &StorageMap,
    pair: &ArchiveLoosePair,
    limits: ArchiveLimits,
    cancel: &AtomicBool,
    budget: &mut ArchiveRunBudget,
) -> ArchiveLooseResult {
    compare_inner(map, pair, limits, cancel, budget, || {})
}

fn compare_inner(
    map: &StorageMap,
    pair: &ArchiveLoosePair,
    limits: ArchiveLimits,
    cancel: &AtomicBool,
    budget: &mut ArchiveRunBudget,
    after_reads: impl FnOnce(),
) -> ArchiveLooseResult {
    let mut result = ArchiveLooseResult {
        pair: pair.clone(),
        names: compare_names(&pair.archive.path, &pair.loose.path),
        member: None,
        storage: None,
        outcome: ArchiveLooseOutcome::Unresolved {
            kind: UnresolvedKind::ReadError,
            reason: String::new(),
        },
    };
    result.outcome = match read_both(
        map,
        pair,
        limits,
        cancel,
        budget,
        after_reads,
        &mut result.member,
        &mut result.storage,
    ) {
        Ok(outcome) => outcome,
        Err(Stop(kind, reason)) => ArchiveLooseOutcome::Unresolved { kind, reason },
    };
    result
}

#[allow(clippy::too_many_arguments)]
fn read_both(
    map: &StorageMap,
    pair: &ArchiveLoosePair,
    limits: ArchiveLimits,
    cancel: &AtomicBool,
    budget: &mut ArchiveRunBudget,
    after_reads: impl FnOnce(),
    member_name: &mut Option<String>,
    storage: &mut Option<(FileStorage, FileStorage)>,
) -> Result<ArchiveLooseOutcome, Stop> {
    let read_error = |reason: String| Stop(UnresolvedKind::ReadError, reason);
    let (archive_storage, archive_print) = observe(map, &pair.archive)?;
    let (loose_storage, loose_print) = observe(map, &pair.loose)?;
    if archive_storage.object() == loose_storage.object() {
        return Err(Stop(
            UnresolvedKind::Storage,
            "both names are the same file on disk".to_string(),
        ));
    }
    *storage = Some((archive_storage, loose_storage));

    // No trusted roots: a link anywhere in either path is refused.
    let trusted = TrustedRoots::none();
    let mut source = ZipArchiveSource::open(&pair.archive.path, &trusted, limits, cancel)
        .map_err(|error| read_error(format!("the zip was refused: {error:?}")))?;
    if source.member_count() != 1 {
        return Err(Stop(
            UnresolvedKind::AmbiguousMembers,
            format!("the zip holds {} files, not one", source.member_count()),
        ));
    }
    let pass = source.verify_all(cancel, budget);
    if let ArchivePassCompletion::Incomplete { reason } = &pass.completion {
        let kind = match reason {
            ArchivePassStopReason::Cancelled => UnresolvedKind::Cancelled,
            ArchivePassStopReason::OuterFileChanged => UnresolvedKind::Changed,
            _ => UnresolvedKind::ReadError,
        };
        return Err(Stop(
            kind,
            format!("the zip was not read in full: {reason:?}"),
        ));
    }
    let [member] = pass.members.as_slice() else {
        return Err(Stop(
            UnresolvedKind::AmbiguousMembers,
            format!("{} members were examined, not one", pass.members.len()),
        ));
    };
    *member_name = Some(member.member_name_display.clone());
    if matches!(
        member.status,
        ArchiveMemberStatus::NestedArchive | ArchiveMemberStatus::EmptyFile
    ) {
        return Err(Stop(
            UnresolvedKind::AmbiguousMembers,
            format!("the only member is not a game file: {:?}", member.status),
        ));
    }
    let name_is_plain = std::str::from_utf8(&member.member_name_raw)
        .is_ok_and(|name| check_member_name(name).is_ok());
    if !name_is_plain {
        return Err(Stop(
            UnresolvedKind::AmbiguousMembers,
            "the only member has an unsafe or unreadable name".to_string(),
        ));
    }
    let hashes = match (&member.status, &member.hashes) {
        (ArchiveMemberStatus::HashComplete, Some(hashes)) => hashes,
        (status, _) => return Err(read_error(format!("the member was not hashed: {status:?}"))),
    };

    let loose = hash_full_file_sha256_bound(&pair.loose.path, &trusted, Some(cancel), &loose_print)
        .map_err(|refusal| {
            use super::exact_duplicate::FullHashRefusal as R;
            let kind = match refusal {
                R::Cancelled => UnresolvedKind::Cancelled,
                R::ChangedWhileReading => UnresolvedKind::Changed,
                _ => UnresolvedKind::ReadError,
            };
            Stop(kind, format!("the loose file: {refusal}"))
        })?;
    after_reads();

    // A new mount table: the storage must still be what it was, too.
    let map = StorageMap::load();
    for (listed, before) in [(&pair.archive, &archive_print), (&pair.loose, &loose_print)] {
        let (_, after) = observe(&map, listed)?;
        if after != *before {
            return Err(Stop(
                UnresolvedKind::Changed,
                format!("'{}' changed during the check", listed.path.display()),
            ));
        }
    }

    if member.logical_size == loose.size_bytes && hashes.sha256 == loose.sha256 {
        return Ok(ArchiveLooseOutcome::SameContents {
            sha256: loose.sha256,
            size_bytes: loose.size_bytes,
        });
    }
    Ok(ArchiveLooseOutcome::Differs {
        archive_sha256: hashes.sha256.clone(),
        archive_bytes: member.logical_size,
        loose_sha256: loose.sha256,
        loose_bytes: loose.size_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use zip::write::SimpleFileOptions;

    const ROM: &[u8] = b"SEGA MEGA DRIVE synthetic rom bytes 0123456789";

    fn listed(path: &Path) -> ListedFile {
        let metadata = std::fs::symlink_metadata(path).unwrap();
        ListedFile {
            path: path.to_path_buf(),
            size_bytes: metadata.len(),
            modified_unix_seconds: metadata.mtime(),
        }
    }

    fn zip_bytes(members: &[(&str, &[u8])], method: zip::CompressionMethod) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in members {
            if name.ends_with('/') {
                writer
                    .add_directory(*name, SimpleFileOptions::default())
                    .unwrap();
                continue;
            }
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default().compression_method(method),
                )
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        pair: ArchiveLoosePair,
    }

    fn fixture_raw(zip: &[u8], loose: &[u8]) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (a, b) = (root.join("Game (USA).zip"), root.join("Game (USA).md"));
        std::fs::write(&a, zip).unwrap();
        std::fs::write(&b, loose).unwrap();
        let pair = ArchiveLoosePair {
            archive: listed(&a),
            loose: listed(&b),
        };
        Fixture { _dir: dir, pair }
    }

    fn fixture(members: &[(&str, &[u8])], loose: &[u8]) -> Fixture {
        fixture_raw(&zip_bytes(members, zip::CompressionMethod::Deflated), loose)
    }

    fn run_with(
        fixture: &Fixture,
        limits: ArchiveLimits,
        after_reads: impl FnOnce(),
    ) -> ArchiveLooseResult {
        compare_inner(
            &StorageMap::load(),
            &fixture.pair,
            limits,
            &AtomicBool::new(false),
            &mut ArchiveRunBudget::new(1 << 30),
            after_reads,
        )
    }

    fn run(fixture: &Fixture) -> ArchiveLooseResult {
        run_with(fixture, ArchiveLimits::default(), || {})
    }

    fn unresolved(result: &ArchiveLooseResult) -> UnresolvedKind {
        match &result.outcome {
            ArchiveLooseOutcome::Unresolved { kind, .. } => *kind,
            other => panic!("expected unresolved, got {other:?}"),
        }
    }

    #[test]
    fn equal_contents_are_the_same_whatever_the_zip_compression() {
        for method in [
            zip::CompressionMethod::Stored,
            zip::CompressionMethod::Deflated,
        ] {
            let fixture = fixture_raw(&zip_bytes(&[("Game.md", ROM)], method), ROM);
            let result = run(&fixture);
            let ArchiveLooseOutcome::SameContents { sha256, size_bytes } = &result.outcome else {
                panic!("{:?}", result.outcome);
            };
            use sha2::{Digest, Sha256};
            let expected: String = Sha256::digest(ROM)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!((sha256, *size_bytes), (&expected, ROM.len() as u64));
            assert_eq!(result.member.as_deref(), Some("Game.md"));
            assert!(result.is_potentially_redundant());
        }
    }

    #[test]
    fn a_folder_entry_holds_no_contents_and_does_not_matter() {
        let result = run(&fixture(&[("dir/", b""), ("dir/Game.md", ROM)], ROM));
        assert!(result.is_potentially_redundant(), "{:?}", result.outcome);
    }

    #[test]
    fn one_changed_byte_of_the_same_size_differs() {
        let mut other = ROM.to_vec();
        other[7] ^= 1;
        let result = run(&fixture(&[("Game.md", ROM)], &other));
        assert!(
            matches!(result.outcome, ArchiveLooseOutcome::Differs { .. }),
            "{:?}",
            result.outcome
        );
        assert!(!result.is_potentially_redundant());
    }

    #[test]
    fn a_longer_loose_file_differs() {
        let mut other = ROM.to_vec();
        other.push(0);
        let result = run(&fixture(&[("Game.md", ROM)], &other));
        assert!(matches!(
            result.outcome,
            ArchiveLooseOutcome::Differs { .. }
        ));
    }

    #[test]
    fn the_zip_container_is_never_what_is_compared() {
        let zip = zip_bytes(&[("Game.md", ROM)], zip::CompressionMethod::Deflated);
        let result = run(&fixture_raw(&zip, &zip));
        assert!(matches!(
            result.outcome,
            ArchiveLooseOutcome::Differs { .. }
        ));
    }

    #[test]
    fn anything_but_one_ordinary_member_is_ambiguous() {
        let cases: [&[(&str, &[u8])]; 5] = [
            &[("Game.md", ROM), ("readme.txt", b"x")],
            &[("Game.md", ROM), ("Other.md", ROM)],
            &[],
            &[("empty.md", b"")],
            &[("inner.zip", ROM)],
        ];
        for members in cases {
            let result = run(&fixture(members, ROM));
            assert_eq!(
                unresolved(&result),
                UnresolvedKind::AmbiguousMembers,
                "{members:?}"
            );
        }
    }

    #[test]
    fn an_unsafe_member_name_is_not_accepted() {
        let result = run(&fixture(&[("../Game.md", ROM)], ROM));
        assert!(matches!(
            result.outcome,
            ArchiveLooseOutcome::Unresolved { .. }
        ));
    }

    #[test]
    fn a_corrupt_member_and_a_non_zip_are_read_errors() {
        let mut zip = zip_bytes(&[("Game.md", ROM)], zip::CompressionMethod::Stored);
        let at = zip.windows(ROM.len()).position(|w| w == ROM).unwrap();
        zip[at + 3] ^= 0xff;
        assert_eq!(
            unresolved(&run(&fixture_raw(&zip, ROM))),
            UnresolvedKind::ReadError
        );
        assert_eq!(
            unresolved(&run(&fixture_raw(ROM, ROM))),
            UnresolvedKind::ReadError
        );
    }

    #[test]
    fn an_encrypted_member_is_a_read_error() {
        let mut zip = zip_bytes(&[("Game.md", ROM)], zip::CompressionMethod::Stored);
        let central = zip.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        zip[6] |= 1;
        zip[central + 8] |= 1;
        assert_eq!(
            unresolved(&run(&fixture_raw(&zip, ROM))),
            UnresolvedKind::ReadError
        );
    }

    #[test]
    fn an_over_limit_member_is_a_read_error() {
        let limits = ArchiveLimits {
            max_member_logical_bytes: 4,
            ..ArchiveLimits::default()
        };
        let result = run_with(&fixture(&[("Game.md", ROM)], ROM), limits, || {});
        assert_eq!(unresolved(&result), UnresolvedKind::ReadError);
    }

    #[test]
    fn a_file_that_is_not_as_listed_is_not_read() {
        type Change = fn(&mut ArchiveLoosePair);
        let changes: [Change; 4] = [
            |pair| pair.archive.size_bytes += 1,
            |pair| pair.archive.modified_unix_seconds += 1,
            |pair| pair.loose.size_bytes += 1,
            |pair| pair.loose.modified_unix_seconds += 1,
        ];
        for change in changes {
            let mut fixture = fixture(&[("Game.md", ROM)], ROM);
            change(&mut fixture.pair);
            let result = run(&fixture);
            assert_eq!(unresolved(&result), UnresolvedKind::Changed);
            assert_eq!(result.member, None);
        }
    }

    #[test]
    fn a_file_changed_after_it_was_read_is_never_reported_the_same() {
        for archive in [true, false] {
            let fixture = fixture(&[("Game.md", ROM)], ROM);
            let listed = if archive {
                &fixture.pair.archive
            } else {
                &fixture.pair.loose
            };
            let path = listed.path.clone();
            let old = std::fs::metadata(&path).unwrap().modified().unwrap();
            let result = run_with(&fixture, ArchiveLimits::default(), || {
                // Same size, same modified time: only the object has changed.
                let bytes = std::fs::read(&path).unwrap();
                std::fs::remove_file(&path).unwrap();
                std::fs::write(&path, bytes).unwrap();
                let file = std::fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(old).unwrap();
            });
            assert_eq!(unresolved(&result), UnresolvedKind::Changed);
        }
    }

    #[test]
    fn links_missing_files_and_unproven_storage_are_refused() {
        let fixture = fixture(&[("Game.md", ROM)], ROM);
        let link = fixture.pair.loose.path.with_file_name("link.md");
        std::os::unix::fs::symlink(&fixture.pair.loose.path, &link).unwrap();
        let mut linked = fixture.pair.clone();
        linked.loose.path = link;
        let mut missing = fixture.pair.clone();
        missing.loose.path = fixture.pair.loose.path.with_file_name("gone.md");
        for pair in [linked, missing] {
            let result = compare_archive_with_loose(
                &StorageMap::load(),
                &pair,
                ArchiveLimits::default(),
                &AtomicBool::new(false),
                &mut ArchiveRunBudget::new(1 << 30),
            );
            assert_eq!(unresolved(&result), UnresolvedKind::Storage);
        }
        for table in [
            "",
            "1 1 8:1 / / rw - fuse.ratarmount x rw\n",
            "1 1 8:1 / / rw - nfs4 x rw\n",
        ] {
            let result = compare_archive_with_loose(
                &StorageMap::from_mountinfo(table),
                &fixture.pair,
                ArchiveLimits::default(),
                &AtomicBool::new(false),
                &mut ArchiveRunBudget::new(1 << 30),
            );
            assert_eq!(unresolved(&result), UnresolvedKind::Storage, "{table}");
        }
    }

    #[test]
    fn a_cancelled_check_decides_nothing() {
        let fixture = fixture(&[("Game.md", ROM)], ROM);
        let result = compare_archive_with_loose(
            &StorageMap::load(),
            &fixture.pair,
            ArchiveLimits::default(),
            &AtomicBool::new(true),
            &mut ArchiveRunBudget::new(1 << 30),
        );
        assert!(matches!(
            result.outcome,
            ArchiveLooseOutcome::Unresolved { .. }
        ));
    }

    #[test]
    fn identical_contents_under_another_region_label_stay_apart() {
        let mut fixture = fixture(&[("Game.md", ROM)], ROM);
        let other = fixture.pair.loose.path.with_file_name("Game (World).md");
        std::fs::rename(&fixture.pair.loose.path, &other).unwrap();
        fixture.pair.loose = listed(&other);
        let result = run(&fixture);
        assert!(matches!(
            result.outcome,
            ArchiveLooseOutcome::SameContents { .. }
        ));
        assert_eq!(result.names, NameAgreement::DifferentLabels);
        assert!(!result.is_potentially_redundant());
    }

    #[test]
    fn names_are_compared_by_title_and_labels() {
        let compare = |a: &str, b: &str| compare_names(Path::new(a), Path::new(b));
        assert_eq!(
            compare("A (USA).zip", "a (usa).md"),
            NameAgreement::SameName
        );
        assert_eq!(
            compare("A (USA).zip", "A (USA) (copy 2).md"),
            NameAgreement::SameName
        );
        assert_eq!(
            compare("A (USA).zip", "A (USA) (Rev 1).md"),
            NameAgreement::DifferentLabels
        );
        assert_eq!(
            compare("A (USA).zip", "A.md"),
            NameAgreement::DifferentLabels
        );
        assert_eq!(
            compare("A (USA).zip", "B (USA).md"),
            NameAgreement::DifferentTitle
        );
        assert_eq!(
            compare("A (USA).zip", "B (Japan).md"),
            NameAgreement::DifferentTitle
        );
    }
}
