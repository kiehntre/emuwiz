//! Read-only comparison of one zip's uncompressed contents with one loose file.
//!
//! The zip itself is never compared with the loose file: its single member is
//! decoded and hashed, and the loose file is hashed in full, both freshly.
//! Saved hashes only choose which pairs to compare. A result is a report and
//! nothing else: no copy is preferred, moved or deleted here, and a pair whose
//! release labels differ is kept apart even when the bytes agree.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::member_path::check_member_name;
use crate::dat::archive::zip::ZipArchiveSource;
use crate::dat::archive::{
    ArchiveMemberSource, ArchiveMemberSourceError, ArchiveMemberStatus, ArchivePassCompletion,
    ArchivePassStopReason, ArchiveRunBudget,
};
use crate::identity_source::hashing::FileFingerprint;
use crate::ingestion::content_registry::{ContentKind, content_kind_for_extension};
use crate::safe_read::{SafeReadRefusal, TrustedRoots, open_bounded_read};

use super::archive_loose_layout::{LayoutProblem, require_one_ordinary_file};
use super::duplicate_dependencies::is_descriptor;
use super::duplicate_storage::{FileStorage, StorageClass, StorageMap};
use super::exact_duplicate::hash_full_file_sha256_bound;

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
    /// The weakest agreement between the zip's name, the loose file's name and,
    /// once known, the member's own name.
    pub names: NameAgreement,
    /// The sole member's name, once known.
    pub member: Option<String>,
    /// Storage of the zip and of the loose file, as observed before reading.
    pub storage: Option<(FileStorage, FileStorage)>,
    pub outcome: ArchiveLooseOutcome,
}

impl ArchiveLooseResult {
    /// Same contents under the same release name, in one self-contained file.
    /// Only these may be counted as potentially redundant.
    pub fn is_potentially_redundant(&self) -> bool {
        matches!(self.outcome, ArchiveLooseOutcome::SameContents { .. })
            && self.names == NameAgreement::SameName
            && self.member.as_ref().is_some_and(|member| {
                is_same_cartridge_type(Path::new(member), &self.pair.loose.path)
            })
    }
}

/// Both names have the same cartridge-image extension. A sheet, a playlist or a
/// disc track (`.cue`, `.m3u`, `.bin`, `.iso`) may need files beside it, so the
/// file alone is not the game and equal bytes prove too little.
fn is_same_cartridge_type(member: &Path, loose: &Path) -> bool {
    let extension = |path: &Path| {
        path.extension()
            .and_then(OsStr::to_str)
            .map(str::to_ascii_lowercase)
    };
    extension(member).is_some_and(|member| {
        extension(loose).is_some_and(|loose| loose == member)
            && content_kind_for_extension(&member) == Some(ContentKind::RomCartridge)
    })
}

/// Allocated bytes of the zips, and of the loose files, of the potentially
/// redundant results: one or the other, never both. Each disk object counts
/// once however often it is listed, and one that has any other hard link counts
/// nothing, because removing the listed name might free nothing. Extents shared
/// by a copy-on-write filesystem are not told apart.
pub fn potential_bytes<'a>(
    results: impl IntoIterator<Item = &'a ArchiveLooseResult>,
) -> (u64, u64) {
    let (mut zips, mut loose) = (BTreeMap::new(), BTreeMap::new());
    for result in results {
        let Some((zip, file)) = &result.storage else {
            continue;
        };
        if !result.is_potentially_redundant() {
            continue;
        }
        for (objects, storage) in [(&mut zips, zip), (&mut loose, file)] {
            if storage.links == 1 {
                objects.insert(storage.object(), storage.allocated_bytes);
            }
        }
    }
    (zips.values().sum(), loose.values().sum())
}

/// How two file names describe the release. A name that is not valid text
/// never agrees with another.
pub fn compare_names(archive: &Path, loose: &Path) -> NameAgreement {
    let (Some(a), Some(b)) = (release_name(archive), release_name(loose)) else {
        return NameAgreement::DifferentTitle;
    };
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

/// The name without a known game or zip extension and without a file manager's
/// written copy marker. A bare number in brackets stays: it may be a year, a
/// volume or a disc. Text after a dot that is no known extension stays too.
fn release_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_lowercase();
    let stem = match name.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && (extension == "zip"
                    || extension == "bin"
                    || is_descriptor(path)
                    || content_kind_for_extension(extension).is_some()) =>
        {
            stem
        }
        _ => &name,
    };
    Some(without_written_copy_marker(stem).to_string())
}

/// `game (copy)`, `game (copy 2)`, `game - copy` and `game - copy (2)` are all
/// `game`. `stem` is lower case.
fn without_written_copy_marker(stem: &str) -> &str {
    let numbered = |open: &str| {
        let (base, number) = stem.strip_suffix(')')?.rsplit_once(open)?;
        ((1..=2).contains(&number.len()) && number.bytes().all(|byte| byte.is_ascii_digit()))
            .then_some(base)
    };
    stem.strip_suffix(" (copy)")
        .or_else(|| numbered(" (copy "))
        .or_else(|| stem.strip_suffix(" - copy"))
        .or_else(|| numbered(" - copy ("))
        .map(str::trim_end)
        .filter(|base| !base.is_empty())
        .unwrap_or(stem)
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
    // Two looks at one path: both must have seen the same object.
    if print
        .object
        .is_none_or(|object| (object.device, object.inode) != storage.object())
    {
        return Err(Stop(
            UnresolvedKind::Changed,
            format!("'{shown}' changed while it was observed"),
        ));
    }
    Ok((storage, print))
}

/// Longer than a step of the clock that Linux stamps changes with (at most
/// 10 ms), with room to spare.
const STAMP_STEP: Duration = Duration::from_millis(100);
/// The same for a filesystem that keeps whole seconds (ext3, HFS+) or two (FAT).
const WHOLE_SECOND_STEP: Duration = Duration::from_millis(2_100);

/// How long a file last changed at `changed` must be left alone before a later
/// change is certain to get a later change time. `None` when the time cannot
/// tell: none is kept, or it lies in the future (the clock was set back).
fn time_left(changed: Duration, now: Duration) -> Option<Duration> {
    if changed.is_zero() {
        return None;
    }
    // A finer stamp is practically never a whole second.
    let step = match changed.subsec_nanos() {
        0 => WHOLE_SECOND_STEP,
        _ => STAMP_STEP,
    };
    let left = changed.checked_add(step)?.saturating_sub(now);
    (left <= step * 2).then_some(left)
}

/// Waits until a later change of the observed file must get a later change time.
/// A file changed within the same step of the clock as its last change keeps its
/// whole stamp, inode number included, so such a change could not be seen.
/// Waits for nothing unless the file was changed a moment ago. A filesystem
/// that takes its change time from the settable modified time (FAT) can still
/// hide a change whose modified time was put back.
fn wait_for_a_stamp_that_tells(print: &FileFingerprint, cancel: &AtomicBool) -> Result<(), Stop> {
    let changed = print.object.and_then(|object| {
        Some(Duration::new(
            u64::try_from(object.changed_seconds).ok()?,
            u32::try_from(object.changed_nanoseconds).ok()?,
        ))
    });
    let started = Instant::now();
    loop {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok();
        let left = changed.zip(now).and_then(|(at, now)| time_left(at, now));
        match left {
            Some(left) if left.is_zero() => return Ok(()),
            // The clock can be set back while this waits.
            Some(_) if started.elapsed() <= WHOLE_SECOND_STEP * 3 => {}
            _ => {
                return Err(Stop(
                    UnresolvedKind::Changed,
                    format!(
                        "'{}' has a change time that cannot show a later change",
                        print.path.display()
                    ),
                ));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(Stop(UnresolvedKind::Cancelled, "cancelled".to_string()));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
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
    compare_inner(map, pair, limits, cancel, budget, &mut |_| {})
}

/// Moments a test can act at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Both files were observed; nothing is open yet.
    Observed,
    /// Both files were read; neither has been looked at again.
    Read,
}

fn compare_inner(
    map: &StorageMap,
    pair: &ArchiveLoosePair,
    limits: ArchiveLimits,
    cancel: &AtomicBool,
    budget: &mut ArchiveRunBudget,
    at: &mut dyn FnMut(Stage),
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
        at,
        &mut result.member,
        &mut result.storage,
    ) {
        Ok(outcome) => outcome,
        Err(Stop(kind, reason)) => ArchiveLooseOutcome::Unresolved { kind, reason },
    };
    if let Some(member) = result.member.as_deref().map(Path::new) {
        result.names = result
            .names
            .max(compare_names(&pair.archive.path, member))
            .max(compare_names(member, &pair.loose.path));
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn read_both(
    map: &StorageMap,
    pair: &ArchiveLoosePair,
    limits: ArchiveLimits,
    cancel: &AtomicBool,
    budget: &mut ArchiveRunBudget,
    at: &mut dyn FnMut(Stage),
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
    for print in [&archive_print, &loose_print] {
        wait_for_a_stamp_that_tells(print, cancel)?;
    }
    *storage = Some((archive_storage, loose_storage));

    at(Stage::Observed);

    // No trusted roots: a link anywhere in either path is refused.
    let trusted = TrustedRoots::none();
    let opened = open_bounded_read(&pair.archive.path, &trusted).map_err(|refusal| {
        let kind = match refusal {
            SafeReadRefusal::ChangedWhileOpening => UnresolvedKind::Changed,
            _ => UnresolvedKind::ReadError,
        };
        Stop(kind, format!("the zip was refused: {}", refusal.detail()))
    })?;
    // The path may lead to another file by now, and back again before the last
    // look at it. What is open must be the observed object itself, before any
    // of it is read.
    if !archive_print.describes_open(opened.handle()) {
        return Err(Stop(
            UnresolvedKind::Changed,
            "the zip that was opened is not the one that was observed".to_string(),
        ));
    }
    let mut source = ZipArchiveSource::from_safe_file(&pair.archive.path, opened, limits, cancel)
        .map_err(|error| match error {
        ArchiveMemberSourceError::Cancelled => {
            Stop(UnresolvedKind::Cancelled, "cancelled".to_string())
        }
        error => read_error(format!("the zip was refused: {error:?}")),
    })?;
    if source.member_count() != 1 {
        return Err(Stop(
            UnresolvedKind::AmbiguousMembers,
            format!("the zip holds {} files, not one", source.member_count()),
        ));
    }
    let (file, info) = source.file_and_preflight();
    require_one_ordinary_file(file, info).map_err(|problem| match problem {
        LayoutProblem::NotOneFile(reason) => Stop(UnresolvedKind::AmbiguousMembers, reason),
        LayoutProblem::Unreadable(reason) => read_error(format!("the zip: {reason}")),
    })?;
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
    at(Stage::Read);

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
        mut at: impl FnMut(Stage),
    ) -> ArchiveLooseResult {
        compare_inner(
            &StorageMap::load(),
            &fixture.pair,
            limits,
            &AtomicBool::new(false),
            &mut ArchiveRunBudget::new(1 << 30),
            &mut at,
        )
    }

    fn run(fixture: &Fixture) -> ArchiveLooseResult {
        run_with(fixture, ArchiveLimits::default(), |_| {})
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
            let fixture = fixture_raw(&zip_bytes(&[("Game (USA).md", ROM)], method), ROM);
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
            assert_eq!(result.member.as_deref(), Some("Game (USA).md"));
            assert!(result.is_potentially_redundant());
        }
    }

    #[test]
    fn a_member_inside_a_folder_is_accepted_without_a_folder_entry() {
        let result = run(&fixture(&[("dir/Game (USA).md", ROM)], ROM));
        assert!(result.is_potentially_redundant(), "{:?}", result.outcome);
        let result = run(&fixture(&[("dir/", b""), ("dir/Game (USA).md", ROM)], ROM));
        assert_eq!(unresolved(&result), UnresolvedKind::AmbiguousMembers);
    }

    #[test]
    fn one_changed_byte_of_the_same_size_differs() {
        let mut other = ROM.to_vec();
        other[7] ^= 1;
        let result = run(&fixture(&[("Game (USA).md", ROM)], &other));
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
        let result = run(&fixture(&[("Game (USA).md", ROM)], &other));
        assert!(matches!(
            result.outcome,
            ArchiveLooseOutcome::Differs { .. }
        ));
    }

    #[test]
    fn the_zip_container_is_never_what_is_compared() {
        let zip = zip_bytes(&[("Game (USA).md", ROM)], zip::CompressionMethod::Deflated);
        let result = run(&fixture_raw(&zip, &zip));
        assert!(matches!(
            result.outcome,
            ArchiveLooseOutcome::Differs { .. }
        ));
    }

    #[test]
    fn anything_but_one_ordinary_member_is_ambiguous() {
        let cases: [&[(&str, &[u8])]; 5] = [
            &[("Game (USA).md", ROM), ("readme.txt", b"x")],
            &[("Game (USA).md", ROM), ("Other.md", ROM)],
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
        let result = run(&fixture(&[("../Game (USA).md", ROM)], ROM));
        assert!(matches!(
            result.outcome,
            ArchiveLooseOutcome::Unresolved { .. }
        ));
    }

    #[test]
    fn a_corrupt_member_and_a_non_zip_are_read_errors() {
        let mut zip = zip_bytes(&[("Game (USA).md", ROM)], zip::CompressionMethod::Stored);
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
        let mut zip = zip_bytes(&[("Game (USA).md", ROM)], zip::CompressionMethod::Stored);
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
        let result = run_with(&fixture(&[("Game (USA).md", ROM)], ROM), limits, |_| {});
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
            let mut fixture = fixture(&[("Game (USA).md", ROM)], ROM);
            change(&mut fixture.pair);
            let result = run(&fixture);
            assert_eq!(unresolved(&result), UnresolvedKind::Changed);
            assert_eq!(result.member, None);
        }
    }

    #[test]
    fn a_file_changed_after_it_was_read_is_never_reported_the_same() {
        for archive in [true, false] {
            let fixture = fixture(&[("Game (USA).md", ROM)], ROM);
            let listed = if archive {
                &fixture.pair.archive
            } else {
                &fixture.pair.loose
            };
            let path = listed.path.clone();
            let old = std::fs::metadata(&path).unwrap().modified().unwrap();
            let result = run_with(&fixture, ArchiveLimits::default(), |stage| {
                if stage != Stage::Read {
                    return;
                }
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
    fn a_file_changed_a_moment_ago_is_not_read_until_a_later_change_would_show() {
        let fixture = fixture(&[("Game (USA).md", ROM)], ROM);
        let mut seen = 0;
        run_with(&fixture, ArchiveLimits::default(), |stage| {
            if stage != Stage::Observed {
                return;
            }
            seen += 1;
            for listed in [&fixture.pair.archive, &fixture.pair.loose] {
                let metadata = std::fs::metadata(&listed.path).unwrap();
                let changed = UNIX_EPOCH
                    + Duration::new(metadata.ctime() as u64, metadata.ctime_nsec() as u32);
                assert!(changed + STAMP_STEP <= SystemTime::now());
            }
        });
        assert_eq!(seen, 1);

        // A swap at the first moment anything is read changes the stamp.
        for _ in 0..10 {
            let fixture = self::fixture(&[("Game (USA).md", ROM)], ROM);
            let before = FileFingerprint::observe(&fixture.pair.loose.path).unwrap();
            let path = fixture.pair.loose.path.clone();
            let result = run_with(&fixture, ArchiveLimits::default(), |stage| {
                if stage == Stage::Observed {
                    let old = std::fs::metadata(&path).unwrap().modified().unwrap();
                    // In place: only the change time can tell.
                    std::fs::write(&path, vec![b'x'; ROM.len()]).unwrap();
                    let file = std::fs::File::options().write(true).open(&path).unwrap();
                    file.set_modified(old).unwrap();
                    assert_ne!(FileFingerprint::observe(&path).unwrap(), before);
                }
            });
            assert_eq!(unresolved(&result), UnresolvedKind::Changed);
        }
    }

    #[test]
    fn a_change_time_must_be_old_enough_to_show_a_later_change() {
        let ms = Duration::from_millis;
        let fine = ms(1_000_250);
        assert_eq!(time_left(fine, fine), Some(STAMP_STEP));
        assert_eq!(time_left(fine, fine + ms(60)), Some(ms(40)));
        assert_eq!(time_left(fine, fine + STAMP_STEP), Some(Duration::ZERO));
        // Whole seconds: the change may have been up to two seconds later.
        let whole = ms(1_000_000);
        assert_eq!(time_left(whole, whole + ms(990)), Some(ms(1_110)));
        assert_eq!(
            time_left(whole, whole + WHOLE_SECOND_STEP),
            Some(Duration::ZERO)
        );
        // In the future, or not kept at all.
        assert_eq!(time_left(fine + ms(3_600_000), fine), None);
        assert_eq!(time_left(whole + ms(3_600_000), whole), None);
        assert_eq!(time_left(Duration::ZERO, fine), None);
    }

    #[test]
    fn an_unknown_or_future_change_time_is_refused() {
        let fixture = fixture(&[("Game (USA).md", ROM)], ROM);
        let observed = FileFingerprint::observe(&fixture.pair.loose.path).unwrap();
        let mut future = observed.clone();
        future.object.as_mut().unwrap().changed_seconds += 3600;
        let mut unknown = observed;
        unknown.object = None;
        for print in [future, unknown] {
            let refused = wait_for_a_stamp_that_tells(&print, &AtomicBool::new(false));
            assert!(matches!(refused, Err(Stop(UnresolvedKind::Changed, _))));
        }
    }

    #[test]
    fn links_missing_files_and_unproven_storage_are_refused() {
        let fixture = fixture(&[("Game (USA).md", ROM)], ROM);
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
        let fixture = fixture(&[("Game (USA).md", ROM)], ROM);
        let result = compare_archive_with_loose(
            &StorageMap::load(),
            &fixture.pair,
            ArchiveLimits::default(),
            &AtomicBool::new(true),
            &mut ArchiveRunBudget::new(1 << 30),
        );
        assert_eq!(unresolved(&result), UnresolvedKind::Cancelled);
    }

    #[test]
    fn identical_contents_under_another_region_label_stay_apart() {
        let mut fixture = fixture(&[("Game (USA).md", ROM)], ROM);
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

    /// F4: numbers are not copy markers, an unknown ending is part of the name,
    /// and a name that is not text never agrees.
    #[test]
    fn names_that_only_look_alike_are_kept_apart() {
        use std::os::unix::ffi::OsStrExt;
        let compare = |a: &str, b: &str| compare_names(Path::new(a), Path::new(b));
        for (a, b) in [
            ("Sports Game (95).zip", "Sports Game (96).md"),
            ("Collection (1).zip", "Collection (2).md"),
            ("Collection.zip", "Collection (2).md"),
            ("Game v1.zip", "Game v1.2"),
            ("Game Vol. 1.zip", "Game Vol. 2"),
        ] {
            assert_ne!(compare(a, b), NameAgreement::SameName, "{a} {b}");
        }
        for (a, b) in [
            ("A (USA).zip", "A (USA) - Copy (2).md"),
            ("A (USA) (copy).zip", "A (USA).md"),
            ("A.zip", "A.bin"),
            ("A.zip", "A.cue"),
            ("Game v1.2.zip", "Game v1.2.md"),
        ] {
            assert_eq!(compare(a, b), NameAgreement::SameName, "{a} {b}");
        }
        let raw = |bytes: &[u8]| PathBuf::from(OsStr::from_bytes(bytes));
        for (a, b) in [
            (&b"G\xff.zip"[..], &b"G\xfe.md"[..]),
            (b"G\xff v1.zip", b"G\xff v1.2"),
            (b"G\xff.zip", b"G\xff.md"),
        ] {
            assert_eq!(
                compare_names(&raw(a), &raw(b)),
                NameAgreement::DifferentTitle
            );
        }
    }

    /// F3: the member's own name counts as much as the zip's.
    #[test]
    fn a_member_with_another_name_is_not_the_same_release() {
        for (member, names) in [
            ("Game (Japan) (Rev 1).md", NameAgreement::DifferentLabels),
            ("Totally Other (Europe).md", NameAgreement::DifferentTitle),
            ("Game (USA)/Other (USA).md", NameAgreement::DifferentTitle),
        ] {
            let result = run(&fixture(&[(member, ROM)], ROM));
            assert!(
                matches!(result.outcome, ArchiveLooseOutcome::SameContents { .. }),
                "{:?}",
                result.outcome
            );
            assert_eq!(result.names, names, "{member}");
            assert!(!result.is_potentially_redundant());
        }
        let folder = run(&fixture(&[("Any/Game (USA).md", ROM)], ROM));
        assert!(folder.is_potentially_redundant());
    }

    /// F6: only one self-contained cartridge image of the same type counts.
    #[test]
    fn other_types_and_disc_parts_are_never_counted() {
        for (member, loose) in [
            ("Game (USA).md", "Game (USA).sms"),
            ("Game (USA).cue", "Game (USA).cue"),
            ("Game (USA).m3u", "Game (USA).m3u"),
            ("Game (USA).gdi", "Game (USA).gdi"),
            ("Game (USA).bin", "Game (USA).bin"),
            ("Game (USA).iso", "Game (USA).iso"),
            ("Game (USA)", "Game (USA)"),
        ] {
            let mut fixture = fixture(&[(member, ROM)], ROM);
            let path = fixture.pair.loose.path.with_file_name(loose);
            std::fs::rename(&fixture.pair.loose.path, &path).unwrap();
            fixture.pair.loose = listed(&path);
            let result = run(&fixture);
            assert!(
                matches!(result.outcome, ArchiveLooseOutcome::SameContents { .. }),
                "{member}: {:?}",
                result.outcome
            );
            assert!(!result.is_potentially_redundant(), "{member} {loose}");
        }
    }

    /// F5: bytes are counted once per disk object, and never for one that
    /// another name would keep.
    #[test]
    fn a_file_listed_twice_or_linked_elsewhere_is_not_overcounted() {
        let fixture = fixture(&[("Game (USA).md", ROM)], ROM);
        let copy = fixture
            .pair
            .loose
            .path
            .with_file_name("Game (USA) (copy).md");
        std::fs::write(&copy, ROM).unwrap();
        let mut second = fixture.pair.clone();
        second.loose = listed(&copy);
        let check = || {
            [&fixture.pair, &second].map(|pair| {
                compare_archive_with_loose(
                    &StorageMap::load(),
                    pair,
                    ArchiveLimits::default(),
                    &AtomicBool::new(false),
                    &mut ArchiveRunBudget::new(1 << 30),
                )
            })
        };
        let results = check();
        assert!(results.iter().all(|r| r.is_potentially_redundant()));
        let zip = results[0].storage.as_ref().unwrap().0.allocated_bytes;
        let loose: u64 = results
            .iter()
            .map(|r| r.storage.as_ref().unwrap().1.allocated_bytes)
            .sum();
        assert_eq!(potential_bytes(&results), (zip, loose));

        let outside = fixture.pair.archive.path.with_file_name("outside");
        std::fs::hard_link(&fixture.pair.archive.path, outside).unwrap();
        let results = check();
        assert!(results.iter().all(|r| r.is_potentially_redundant()));
        assert_eq!(potential_bytes(&results), (0, loose));
    }

    /// F1: the zip's folder is swapped for another after the zip was observed
    /// and swapped back before it is looked at again, in both directions. No
    /// time stamp of the observed zip changes.
    #[test]
    fn a_zip_swapped_in_for_the_read_only_is_never_the_one_reported() {
        let other: Vec<u8> = ROM.iter().map(|byte| byte ^ 1).collect();
        for (observed, read) in [(&other[..], ROM), (ROM, &other[..])] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let [seen, decoy, parked] = ["seen", "decoy", "parked"].map(|name| root.join(name));
            let when = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1 << 30);
            for (folder, bytes) in [(&seen, observed), (&decoy, read)] {
                std::fs::create_dir(folder).unwrap();
                let path = folder.join("Game (USA).zip");
                let zip = zip_bytes(&[("Game (USA).md", bytes)], zip::CompressionMethod::Stored);
                std::fs::write(&path, zip).unwrap();
                let file = std::fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(when).unwrap();
            }
            let loose = root.join("Game (USA).md");
            std::fs::write(&loose, ROM).unwrap();
            let fixture = Fixture {
                pair: ArchiveLoosePair {
                    archive: listed(&seen.join("Game (USA).zip")),
                    loose: listed(&loose),
                },
                _dir: dir,
            };
            assert_eq!(
                fixture.pair.archive.size_bytes,
                listed(&decoy.join("Game (USA).zip")).size_bytes
            );
            let swap = |a: &Path, b: &Path| {
                std::fs::rename(a, &parked).unwrap();
                std::fs::rename(b, a).unwrap();
                std::fs::rename(&parked, b).unwrap();
            };
            let mut swapped = false;
            let result = run_with(&fixture, ArchiveLimits::default(), |_| {
                swap(&seen, &decoy);
                swapped = !swapped;
            });
            if swapped {
                swap(&seen, &decoy);
            }
            assert_eq!(unresolved(&result), UnresolvedKind::Changed);
            assert_eq!(result.member, None, "nothing of the other zip was read");
        }
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        crc.sum()
    }

    /// One stored entry as it is written, to build zips no writer would.
    #[derive(Clone)]
    struct Raw {
        name: &'static [u8],
        data: &'static [u8],
        /// High byte: the system it was made on.
        made_by: u16,
        attributes: u32,
        listed: bool,
        descriptor: Option<Vec<u8>>,
        /// Bytes after the entry that nothing accounts for.
        stray: &'static [u8],
        extra: &'static [u8],
        local_extra: &'static [u8],
        comment: &'static [u8],
        local_sizes: Option<u32>,
    }

    fn raw(name: &'static [u8], data: &'static [u8]) -> Raw {
        Raw {
            name,
            data,
            made_by: 3 << 8,
            attributes: 0o100_644 << 16,
            listed: true,
            descriptor: None,
            stray: b"",
            extra: b"",
            local_extra: b"",
            comment: b"",
            local_sizes: None,
        }
    }

    fn game() -> Raw {
        raw(b"Game (USA).md", ROM)
    }

    fn folder(name: &'static [u8]) -> Raw {
        Raw {
            attributes: 0o040_755 << 16 | 0x10,
            ..raw(name, b"")
        }
    }

    fn descriptor(signed: bool, wide: bool, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        if signed {
            bytes.extend(b"PK\x07\x08");
        }
        bytes.extend(crc32(data).to_le_bytes());
        for _ in 0..2 {
            let size = (data.len() as u64).to_le_bytes();
            bytes.extend(&size[..if wide { 8 } else { 4 }]);
        }
        bytes
    }

    fn raw_zip(prefix: &[u8], entries: &[Raw], comment: &[u8]) -> Vec<u8> {
        let mut out = prefix.to_vec();
        let mut central = Vec::new();
        let mut count = 0_u16;
        for entry in entries {
            let offset = out.len() as u32;
            let (crc, size) = (crc32(entry.data), entry.data.len() as u32);
            let flags = if entry.descriptor.is_some() { 8_u16 } else { 0 };
            let local = match (&entry.descriptor, entry.local_sizes) {
                (_, Some(claimed)) => claimed,
                (Some(_), None) => 0,
                (None, None) => size,
            };
            let local_crc = if entry.descriptor.is_some() { 0 } else { crc };
            out.extend(b"PK\x03\x04\x14\0");
            out.extend(flags.to_le_bytes());
            out.extend([0; 6]); // stored, no time
            out.extend(local_crc.to_le_bytes());
            out.extend(local.to_le_bytes());
            out.extend(local.to_le_bytes());
            out.extend((entry.name.len() as u16).to_le_bytes());
            out.extend((entry.local_extra.len() as u16).to_le_bytes());
            out.extend(entry.name);
            out.extend(entry.local_extra);
            out.extend(entry.data);
            out.extend(entry.descriptor.iter().flatten());
            out.extend(entry.stray);
            if !entry.listed {
                continue;
            }
            count += 1;
            central.extend(b"PK\x01\x02");
            central.extend((entry.made_by | 20).to_le_bytes());
            central.extend([20, 0]);
            central.extend(flags.to_le_bytes());
            central.extend([0; 6]);
            central.extend(crc.to_le_bytes());
            central.extend(size.to_le_bytes());
            central.extend(size.to_le_bytes());
            central.extend((entry.name.len() as u16).to_le_bytes());
            central.extend((entry.extra.len() as u16).to_le_bytes());
            central.extend((entry.comment.len() as u16).to_le_bytes());
            central.extend([0; 4]);
            central.extend(entry.attributes.to_le_bytes());
            central.extend(offset.to_le_bytes());
            central.extend(entry.name);
            central.extend(entry.extra);
            central.extend(entry.comment);
        }
        let start = out.len() as u32;
        out.extend(&central);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend(count.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(start.to_le_bytes());
        out.extend((comment.len() as u16).to_le_bytes());
        out.extend(comment);
        out
    }

    fn assert_accepted(what: &str, zip: &[u8]) {
        let result = run(&fixture_raw(zip, ROM));
        assert!(
            result.is_potentially_redundant(),
            "{what}: {:?}",
            result.outcome
        );
    }

    fn assert_ambiguous(what: &str, zip: &[u8]) {
        let result = run(&fixture_raw(zip, ROM));
        assert!(
            matches!(
                result.outcome,
                ArchiveLooseOutcome::Unresolved {
                    kind: UnresolvedKind::AmbiguousMembers,
                    ..
                }
            ),
            "{what}: {:?}",
            result.outcome
        );
    }

    #[test]
    fn ordinary_zips_of_one_file_are_accepted() {
        let one = |entry: Raw| raw_zip(b"", &[entry], b"");
        assert_accepted("plain", &one(game()));
        assert_accepted(
            "torrentzip",
            &raw_zip(b"", &[game()], b"TORRENTZIPPED-0A1B2C3D"),
        );
        assert_accepted(
            "made on DOS",
            &one(Raw {
                made_by: 0,
                attributes: 0x20,
                ..game()
            }),
        );
        let stamp = b"UT\x05\0\x01\0\0\0\0";
        assert_accepted(
            "time stamps",
            &one(Raw {
                extra: stamp,
                local_extra: stamp,
                ..game()
            }),
        );
        for (signed, wide) in [(true, false), (false, false), (true, true), (false, true)] {
            assert_accepted(
                "sizes after the data",
                &one(Raw {
                    descriptor: Some(descriptor(signed, wide, ROM)),
                    ..game()
                }),
            );
        }
    }

    /// F2: special members, whatever their bytes say.
    #[test]
    fn a_member_that_is_no_ordinary_file_is_refused() {
        for mode in [
            0o120_777_u32,
            0o010_644,
            0o040_755,
            0o020_644,
            0o060_644,
            0o140_644,
        ] {
            for made_by in [3_u16, 19, 0] {
                let entry = Raw {
                    made_by: made_by << 8,
                    attributes: mode << 16,
                    ..game()
                };
                assert_ambiguous(&format!("{mode:o}"), &raw_zip(b"", &[entry], b""));
            }
        }
        for attributes in [0x10, 0x08] {
            let entry = Raw {
                made_by: 0,
                attributes,
                ..game()
            };
            assert_ambiguous("DOS folder or label", &raw_zip(b"", &[entry], b""));
        }
    }

    /// F2: no folder entry of any kind. Even empty ones add headers, names and
    /// stamps without limit.
    #[test]
    fn a_folder_entry_is_refused_whatever_it_holds() {
        let hiding = Raw {
            data: b"another whole game",
            ..folder(b"a/")
        };
        let odd_mode = Raw {
            attributes: 0o120_777 << 16,
            ..folder(b"a/")
        };
        let member = raw(b"a/Game (USA).md", ROM);
        for entry in [
            hiding,
            odd_mode,
            folder(b"a/"),
            folder(b"Second Game (Japan).md/"),
            folder(b"../../x/"),
            folder(b"/"),
            folder(b"a//"),
            folder(b"\xff/"),
        ] {
            let what = String::from_utf8_lossy(entry.name).into_owned();
            for entries in [
                [entry.clone(), member.clone()],
                [member.clone(), entry.clone()],
            ] {
                assert_ambiguous(&what, &raw_zip(b"", &entries, b""));
            }
        }
        let stamped = Raw {
            local_extra: b"UX\x0c\0twelve bytes",
            ..folder(b"a/")
        };
        let mut repeated = vec![stamped; 900];
        repeated.push(member);
        assert_ambiguous("900 folders", &raw_zip(b"", &repeated, b""));
    }

    /// F2: every byte of the zip belongs to the one listed file.
    #[test]
    fn bytes_outside_the_listed_entry_are_refused() {
        let zip = |entry: Raw| raw_zip(b"", &[entry], b"");
        assert_ambiguous("prefix", &raw_zip(b"9000 bytes", &[game()], b""));
        assert_ambiguous(
            "a whole zip first",
            &raw_zip(&zip(raw(b"Other.md", b"other")), &[game()], b""),
        );
        let hidden = Raw {
            listed: false,
            ..raw(b"Hidden (Japan).md", b"hidden")
        };
        assert_ambiguous(
            "hidden after",
            &raw_zip(b"", &[game(), hidden.clone()], b""),
        );
        assert_ambiguous("hidden before", &raw_zip(b"", &[hidden, game()], b""));
        for stray in [&b"x"[..], b"sixteen bytes!!!", b"PK\x07\x08twelve bytes"] {
            assert_ambiguous("gap", &zip(Raw { stray, ..game() }));
        }
        assert_ambiguous("comment", &raw_zip(b"", &[game()], b"a note"));
        assert_ambiguous(
            "comment like a torrentzip stamp",
            &raw_zip(b"", &[game()], b"TORRENTZIPPED-NOT-HEX!"),
        );
        assert_ambiguous(
            "entry comment",
            &zip(Raw {
                comment: b"note",
                ..game()
            }),
        );
        // The Info-ZIP Unicode path field gives the member a second name.
        let mut second_name = b"up\x12\0\x01".to_vec();
        second_name.extend(crc32(b"Game (USA).md").to_le_bytes());
        second_name.extend(b"Other (JP).md");
        let second_name: &'static [u8] = second_name.leak();
        // Known fields repeated, or longer than their use, are room for data.
        let stamp = |id: &[u8], size: u16, data: &[u8]| {
            let mut field = id.to_vec();
            field.extend(size.to_le_bytes());
            field.extend(data);
            field
        };
        let repeated: &'static [u8] = stamp(b"UX", 12, b"twelve bytes").repeat(2).leak();
        let many: &'static [u8] = stamp(b"UX", 12, b"twelve bytes").repeat(900).leak();
        let long: &'static [u8] = stamp(b"UX", 13, b"thirteen byte").leak();
        for extra in [second_name, b"\xfe\xca\x01\0z", repeated, many, long] {
            assert_ambiguous("listed extra", &zip(Raw { extra, ..game() }));
            assert_ambiguous(
                "local extra",
                &zip(Raw {
                    local_extra: extra,
                    ..game()
                }),
            );
        }
    }

    /// F2: sizes written after the data must repeat the listing exactly.
    #[test]
    fn a_descriptor_that_hides_or_contradicts_is_refused() {
        let good = descriptor(true, false, ROM);
        let mut wrong_crc = good.clone();
        wrong_crc[4] ^= 1;
        let mut wrong_size = good.clone();
        wrong_size[8] ^= 1;
        let mut unsigned = good.clone();
        unsigned[0] = b'X';
        let mut longer = good.clone();
        longer.extend(b"more");
        for bytes in [wrong_crc, wrong_size, unsigned, longer, Vec::new()] {
            let entry = Raw {
                descriptor: Some(bytes.clone()),
                ..game()
            };
            assert_ambiguous(&format!("{bytes:?}"), &raw_zip(b"", &[entry], b""));
        }
        let entry = Raw {
            descriptor: Some(good),
            local_sizes: Some(7),
            ..game()
        };
        assert_ambiguous("local sizes", &raw_zip(b"", &[entry], b""));
    }
}
