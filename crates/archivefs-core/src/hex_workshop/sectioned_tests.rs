//! Large files are read in sections, edits stay in a bounded overlay, the
//! original is never written, and patches match the in-memory encoder.

use super::*;
use crate::memory_card_manager::sha256_hex;
use crate::standalone_patch::{apply_bps, apply_ips};
use std::os::unix::fs::{PermissionsExt, symlink};

type ReadHook = Box<dyn FnOnce(&Path)>;

thread_local! {
    /// Runs once right after the next file read on this thread.
    static AFTER_READ: std::cell::RefCell<Option<ReadHook>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn after_read(path: &Path) {
    if let Some(hook) = AFTER_READ.with(|hook| hook.borrow_mut().take()) {
        hook(path);
    }
}

thread_local! {
    /// Runs once right before the next copy is given its name.
    static BEFORE_PUBLISH: std::cell::RefCell<Option<ReadHook>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn before_publish(destination: &Path) {
    if let Some(hook) = BEFORE_PUBLISH.with(|hook| hook.borrow_mut().take()) {
        hook(destination);
    }
}

fn before_next_publish(hook: impl FnOnce(&Path) + 'static) {
    BEFORE_PUBLISH.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

fn after_next_read(hook: impl FnOnce(&Path) + 'static) {
    AFTER_READ.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

fn fixture(bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disc.iso");
    fs::write(&path, bytes).unwrap();
    (dir, path)
}

fn memory(bytes: Vec<u8>) -> SectionedDocument {
    SectionedDocument::from_source(Box::new(BytesSource(bytes))).unwrap()
}

/// Deterministic bytes (xorshift), so failures reproduce.
fn noise(seed: u64, length: usize) -> Vec<u8> {
    let mut state = seed | 1;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

#[test]
fn windows_read_the_file_in_place_and_stop_at_its_end() {
    let bytes = noise(1, 10_000);
    let (_dir, path) = fixture(&bytes);
    let document = SectionedDocument::open(&path, &TrustedRoots::none()).unwrap();
    assert_eq!(document.len(), 10_000);
    assert_eq!(document.source(), Some(path.as_path()));
    assert_eq!(document.read(4090, 20).unwrap(), bytes[4090..4110]);
    assert_eq!(document.read(9_990, 64).unwrap(), bytes[9_990..]);
    assert!(document.read(10_000, 16).unwrap().is_empty());
    assert_eq!(document.read(10_001, 1), Err(HexError::OutOfRange));
    assert!(matches!(
        document.read(0, MAX_WINDOW_BYTES + 1),
        Err(HexError::Unsupported(_))
    ));
}

#[test]
fn edits_stay_in_the_overlay_and_the_original_is_untouched() {
    let bytes = noise(2, 3 * PAGE_BYTES);
    let (_dir, path) = fixture(&bytes);
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    let mut document = SectionedDocument::open(&path, &TrustedRoots::none()).unwrap();
    // Across the first page boundary.
    document.set_bytes(4094, b"ABCD").unwrap();
    assert_eq!(document.read(4092, 8).unwrap()[2..6], *b"ABCD");
    assert_eq!(document.read_original(4092, 8).unwrap(), bytes[4092..4100]);
    assert_eq!(document.overlay_bytes(), 2 * PAGE_BYTES);
    let changes = document.changes().unwrap();
    assert_eq!(changes.ranges.len(), 1);
    assert!(changes.ranges[0].start >= 4094 && changes.ranges[0].end <= 4098);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);

    // Writing the original bytes back drops the pages again.
    document.set_bytes(4094, &bytes[4094..4098]).unwrap();
    assert!(!document.is_modified());
    assert_eq!(document.overlay_bytes(), 0);
    assert!(document.changes().unwrap().ranges.is_empty());
}

#[test]
fn undo_and_revert_restore_earlier_views() {
    let mut document = memory(vec![b'a'; 3 * PAGE_BYTES]);
    document.set_bytes(0, b"bb").unwrap();
    document.set_bytes(1, b"cc").unwrap();
    document.set_bytes(1, b"cc").unwrap(); // no change, no history
    document.set_bytes(PAGE_BYTES as u64 * 2, b"z").unwrap();
    assert_eq!(document.read(0, 4).unwrap(), b"bcca");
    assert!(document.undo().unwrap());
    assert!(document.undo().unwrap());
    assert_eq!(document.read(0, 4).unwrap(), b"bbaa");
    assert_eq!(document.read(PAGE_BYTES as u64 * 2, 1).unwrap(), b"a");
    assert!(document.undo().unwrap());
    assert!(!document.is_modified());
    assert!(!document.undo().unwrap());
    document.set_bytes(5, b"q").unwrap();
    document.revert_all();
    assert!(!document.is_modified() && !document.can_undo());
    assert_eq!(
        document.set_bytes(3 * PAGE_BYTES as u64 - 1, b"xy"),
        Err(HexError::OutOfRange)
    );
    assert_eq!(
        document.set_bytes(u64::MAX, b"x"),
        Err(HexError::OutOfRange)
    );
}

#[test]
fn the_overlay_is_bounded_and_a_refused_edit_changes_nothing() {
    let pages = MAX_OVERLAY_BYTES / PAGE_BYTES;
    let mut document = memory(vec![0; (pages + 2) * PAGE_BYTES]);
    for page in 0..pages {
        document
            .set_bytes((page * PAGE_BYTES) as u64, &[1])
            .unwrap();
    }
    assert_eq!(document.overlay_bytes(), MAX_OVERLAY_BYTES);
    let last = (pages * PAGE_BYTES) as u64;
    assert_eq!(document.set_bytes(last, &[1]), Err(HexError::TooManyEdits));
    assert_eq!(document.read(last, 1).unwrap(), [0]);
    // Changing an edited page, or putting one back, is still allowed.
    document.set_bytes(1, &[2]).unwrap();
    document.set_bytes(0, &[0, 0]).unwrap();
    document.set_bytes(last, &[1]).unwrap();
    assert_eq!(document.overlay_bytes(), MAX_OVERLAY_BYTES);
    assert_eq!(document.changes().unwrap().differing, pages as u64);
}

#[test]
fn undo_forgets_the_oldest_steps_past_its_bound() {
    let mut document = memory(vec![0; 2 * MAX_WINDOW_BYTES]);
    let block = vec![7; MAX_WINDOW_BYTES];
    for round in 0..(MAX_HISTORY_BYTES / MAX_WINDOW_BYTES + 1) {
        let fill = vec![round as u8 + 1; MAX_WINDOW_BYTES];
        document
            .set_bytes(0, if round == 0 { &block } else { &fill })
            .unwrap();
    }
    assert!(document.history_trimmed());
    while document.undo().unwrap() {}
    // The first step was forgotten, so its change stays.
    assert_eq!(document.read(0, 1).unwrap(), [7]);
}

#[test]
fn search_finds_the_edited_bytes_across_section_boundaries() {
    let length = SCAN_BYTES + 100;
    let mut document = memory(vec![0; length]);
    let straddle = SCAN_BYTES as u64 - 2;
    document.set_bytes(straddle, b"HEXDEX").unwrap();
    document.set_bytes(10, b"HEXDEX").unwrap();
    let progress = Progress::new();
    assert_eq!(document.find(b"HEXDEX", 0, &progress).unwrap(), Some(10));
    assert_eq!(
        document.find(b"HEXDEX", 11, &progress).unwrap(),
        Some(straddle)
    );
    assert_eq!(
        document.find(b"HEXDEX", straddle + 1, &progress).unwrap(),
        None
    );
    assert_eq!(progress.fraction(), Some(1.0));
    assert_eq!(
        document
            .find(b"\0\0", length as u64 - 1, &progress)
            .unwrap(),
        None
    );
    assert!(matches!(
        document.find(b"", 0, &progress),
        Err(HexError::Unsupported(_))
    ));

    let stopped = Progress::new();
    stopped.cancel();
    assert_eq!(document.find(b"X", 0, &stopped), Err(HexError::Cancelled));
}

#[test]
fn compare_counts_every_difference_like_the_save_editor() {
    for seed in 0..40 {
        let left = noise(seed, 1000 + seed as usize * 37);
        let mut right = left.clone();
        right.truncate(right.len() - (seed as usize % 3) * 5);
        for at in noise(seed + 100, 12) {
            let at = at as usize * 3 % right.len();
            right[at] ^= 0x55;
        }
        let document = memory(left.clone());
        let summary = document
            .compare(&BytesSource(right.clone()), &Progress::new())
            .unwrap();
        let expected = diff::ranges(&left, &right);
        let listed: Vec<Range<u64>> = expected
            .iter()
            .map(|range| range.start as u64..range.end as u64)
            .collect();
        assert_eq!(summary.ranges, listed, "seed {seed}");
        assert_eq!(
            summary.differing,
            expected.iter().map(|range| range.len() as u64).sum::<u64>()
        );
        assert!(!summary.truncated);
    }
}

#[test]
fn compare_lists_a_bounded_number_of_ranges_but_counts_them_all() {
    let left = vec![0; MAX_LISTED_RANGES * 4];
    let right: Vec<u8> = (0..left.len()).map(|at| (at % 2) as u8).collect();
    let summary = memory(left)
        .compare(&BytesSource(right), &Progress::new())
        .unwrap();
    assert_eq!(summary.ranges.len(), MAX_LISTED_RANGES);
    assert!(summary.truncated);
    assert_eq!(summary.differing, MAX_LISTED_RANGES as u64 * 2);
}

#[test]
fn a_copy_is_a_new_file_and_never_replaces_one() {
    let bytes = noise(3, SCAN_BYTES + 5000);
    let (dir, path) = fixture(&bytes);
    let mut document = SectionedDocument::open(&path, &TrustedRoots::none()).unwrap();
    document.set_bytes(SCAN_BYTES as u64 + 1, b"copy").unwrap();
    let copy = dir.path().join("disc-edited.iso");
    document.save_copy(&copy, &Progress::new()).unwrap();
    let mut expected = bytes.clone();
    expected[SCAN_BYTES + 1..SCAN_BYTES + 5].copy_from_slice(b"copy");
    assert_eq!(fs::read(&copy).unwrap(), expected);

    assert_eq!(
        document.save_copy(&path, &Progress::new()),
        Err(HexError::DestinationExists(path.clone()))
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);

    let stopped = Progress::new();
    stopped.cancel();
    let partial = dir.path().join("partial.iso");
    assert_eq!(
        document.save_copy(&partial, &stopped),
        Err(HexError::Cancelled)
    );
    assert!(!partial.exists());
}

#[test]
fn a_file_changed_on_disk_is_refused_instead_of_mixed() {
    let (_dir, path) = fixture(&noise(4, 8192));
    let document = SectionedDocument::open(&path, &TrustedRoots::none()).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"more")
        .unwrap();
    assert_eq!(document.read(0, 16), Err(HexError::Changed(path.clone())));
}

#[test]
fn links_and_folders_are_refused() {
    let (dir, path) = fixture(b"data");
    let link = dir.path().join("link.iso");
    symlink(&path, &link).unwrap();
    assert!(matches!(
        SectionedDocument::open(&link, &TrustedRoots::none()),
        Err(HexError::NotAFile(_))
    ));
    assert!(matches!(
        SectionedDocument::open(dir.path(), &TrustedRoots::none()),
        Err(HexError::NotAFile(_))
    ));
}

#[test]
fn compressed_containers_are_named() {
    let (_dir, path) = fixture(b"MComprHD\0\0\0\x0c\0\0\0\x05");
    let document = SectionedDocument::open(&path, &TrustedRoots::none()).unwrap();
    assert!(document.note().unwrap().contains("CHD"));
    assert!(container_note(b"PK\x03\x04rest").unwrap().contains("ZIP"));
    assert!(container_note(b"#RZIPv1").unwrap().contains("RetroArch"));
    assert_eq!(container_note(b"\x80\x37\x12\x40"), None);
    assert_eq!(container_note(b""), None);
}

#[test]
fn small_files_use_the_proved_in_memory_patches() {
    let original = noise(5, 9000);
    let mut document = memory(original.clone());
    assert_eq!(
        document.patch(PatchKind::Bps, &Progress::new()),
        Err(HexError::Patch(PatchExportError::NoChanges))
    );
    document.set_bytes(100, b"patched").unwrap();
    document.set_bytes(8999, b"!").unwrap();
    let edited = {
        let mut bytes = original.clone();
        bytes[100..107].copy_from_slice(b"patched");
        bytes[8999] = b'!';
        bytes
    };
    for kind in [PatchKind::Ips, PatchKind::Bps] {
        let patch = document.patch(kind, &Progress::new()).unwrap();
        assert_eq!(
            patch,
            patch_export::create(kind, &original, &edited).unwrap()
        );
    }
    assert_eq!(
        apply_ips(
            &original,
            &document.patch(PatchKind::Ips, &Progress::new()).unwrap()
        )
        .unwrap(),
        edited
    );
}

#[test]
fn the_streamed_bps_is_the_in_memory_patch_byte_for_byte() {
    for seed in 0..60 {
        let length = 2 * PAGE_BYTES + 100 + seed as usize * 131;
        let original = noise(seed + 1000, length);
        let mut document = memory(original.clone());
        let mut edited = original.clone();
        let positions = noise(seed + 2000, 1 + seed as usize % 20);
        for (index, at) in positions.iter().enumerate() {
            let at = (*at as usize * 61 + index * 997) % (length - 3);
            let bytes = noise(seed * 31 + index as u64, 1 + index % 3);
            document.set_bytes(at as u64, &bytes).unwrap();
            edited[at..at + bytes.len()].copy_from_slice(&bytes);
        }
        if edited == original {
            continue;
        }
        let streamed = document.streamed_bps(&Progress::new()).unwrap();
        assert_eq!(
            streamed,
            patch_export::create(PatchKind::Bps, &original, &edited).unwrap(),
            "seed {seed}"
        );
        assert_eq!(apply_bps(&original, &streamed).unwrap(), edited);
    }
}

#[test]
fn a_file_past_the_in_memory_limit_exports_bps_and_explains_ips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    let length = MAX_DOCUMENT_BYTES + 4096;
    File::create(&path).unwrap().set_len(length).unwrap(); // sparse
    let mut document = SectionedDocument::open(&path, &TrustedRoots::none()).unwrap();
    document.set_bytes(length - 3, b"end").unwrap();
    document.set_bytes(5, b"start").unwrap();
    assert_eq!(
        document.patch(PatchKind::Ips, &Progress::new()),
        Err(HexError::Patch(PatchExportError::BeyondIpsRange))
    );
    let destination = dir.path().join("big.bps");
    document
        .export_patch(PatchKind::Bps, &destination, &Progress::new())
        .unwrap();
    let patch = fs::read(&destination).unwrap();
    assert_eq!(standalone_patch::inspection_refusal(true, &patch), None);
    // The patch writes only the changed bytes.
    assert!(patch.len() < 64, "{} bytes", patch.len());
    let original_sha = sha256_hex(&vec![0; length as usize]);
    assert_eq!(sha256_hex(&fs::read(&path).unwrap()), original_sha);
}

#[test]
fn checksums_stream_through_both_views() {
    let original = noise(6, SCAN_BYTES + 777);
    let mut document = memory(original.clone());
    document.set_bytes(SCAN_BYTES as u64, b"sum").unwrap();
    let mut edited = original.clone();
    edited[SCAN_BYTES..SCAN_BYTES + 3].copy_from_slice(b"sum");
    let progress = Progress::new();
    assert_eq!(
        document.checksums(true, &progress).unwrap(),
        super::super::checksums::of(&original)
    );
    assert_eq!(
        document.checksums(false, &progress).unwrap(),
        super::super::checksums::of(&edited)
    );
}

#[test]
fn a_change_during_the_last_read_is_refused_not_kept() {
    let bytes = noise(7, 5000);
    let (dir, path) = fixture(&bytes);
    let document = SectionedDocument::open(&path, &TrustedRoots::none()).unwrap();
    // The file changes while its only section is being read.
    after_next_read(|path| {
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b"late")
            .unwrap();
    });
    let copy = dir.path().join("copy.bin");
    assert_eq!(
        document.save_copy(&copy, &Progress::new()),
        Err(HexError::Changed(path.clone()))
    );
    assert!(!copy.exists());
    let document = SectionedDocument::open(&path, &TrustedRoots::none()).unwrap();
    after_next_read(|path| fs::write(path, b"x").unwrap());
    assert!(matches!(
        document.checksums(true, &Progress::new()),
        Err(HexError::Changed(_))
    ));
}

/// Bytes that run a hook when a given offset is read (and then fail).
struct Tripwire {
    bytes: Vec<u8>,
    at: u64,
    hook: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl ByteSource for Tripwire {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<(), HexError> {
        if offset >= self.at
            && let Some(hook) = self.hook.lock().unwrap().take()
        {
            hook();
            return Err(HexError::Io("read failed".into()));
        }
        BytesSource(self.bytes.clone()).read_at(offset, buffer)
    }
}

fn staging_leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".emuwiz-partial-"))
        .collect()
}

fn tripwire(seed: u64, hook: impl FnOnce() + Send + 'static) -> SectionedDocument {
    let source = Tripwire {
        bytes: noise(seed, SCAN_BYTES + 10),
        at: SCAN_BYTES as u64,
        hook: std::sync::Mutex::new(Some(Box::new(hook))),
    };
    SectionedDocument::from_source(Box::new(source)).unwrap()
}

#[test]
fn a_failed_copy_leaves_no_file_and_a_file_put_at_its_name_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("copy.iso");
    let theirs = copy.clone();
    // Someone puts their own file at the name while the copy is written,
    // then the copy fails.
    let document = tripwire(8, move || {
        fs::write(&theirs, b"the user's own file").unwrap()
    });
    assert!(document.save_copy(&copy, &Progress::new()).is_err());
    assert_eq!(fs::read(&copy).unwrap(), b"the user's own file");
    assert!(staging_leftovers(dir.path()).is_empty());

    // Without interference nothing is left behind at all.
    let document = tripwire(9, || {});
    let other = dir.path().join("other.iso");
    assert!(document.save_copy(&other, &Progress::new()).is_err());
    assert!(!other.exists());
    assert!(staging_leftovers(dir.path()).is_empty());
}

#[test]
fn a_file_put_at_the_name_just_before_publishing_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("copy.iso");
    let document = memory(noise(10, 5000));
    // The interleaving a check-then-delete cleanup loses: the name is
    // taken after the copy is written and before it is published.
    before_next_publish(|destination| fs::write(destination, b"the user's own file").unwrap());
    assert_eq!(
        document.save_copy(&copy, &Progress::new()),
        Err(HexError::DestinationExists(copy.clone()))
    );
    assert_eq!(fs::read(&copy).unwrap(), b"the user's own file");
    assert!(staging_leftovers(dir.path()).is_empty());

    // A normal copy is published under its name and leaves no staging file.
    let fresh = dir.path().join("fresh.iso");
    document.save_copy(&fresh, &Progress::new()).unwrap();
    assert_eq!(fs::read(&fresh).unwrap(), noise(10, 5000));
    assert_eq!(
        fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(staging_leftovers(dir.path()).is_empty());
}

/// Counts reads, so a test can show a step reads nothing.
struct Counted {
    bytes: Vec<u8>,
    reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl ByteSource for Counted {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<(), HexError> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        BytesSource(self.bytes.clone()).read_at(offset, buffer)
    }
}

#[test]
fn edits_with_originals_read_ahead_read_nothing_and_match() {
    use std::sync::atomic::Ordering::SeqCst;
    let bytes = noise(31, 5 * PAGE_BYTES + 77);
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut ahead = SectionedDocument::from_source(Box::new(Counted {
        bytes: bytes.clone(),
        reads: std::sync::Arc::clone(&reads),
    }))
    .unwrap();
    let mut direct = memory(bytes.clone());
    let edits: [(u64, Vec<u8>); 3] = [
        (PAGE_BYTES as u64 - 3, vec![0xAB; 10]),
        (2 * PAGE_BYTES as u64 + 5, vec![1, 2, 3]),
        (PAGE_BYTES as u64, vec![0xCD; PAGE_BYTES + 9]),
    ];
    for (offset, change) in &edits {
        let originals = ahead.originals(*offset, change.len()).unwrap();
        let before = reads.load(SeqCst);
        ahead.set_bytes_with(*offset, change, &originals).unwrap();
        assert_eq!(reads.load(SeqCst), before, "the edit read the file");
        direct.set_bytes(*offset, change).unwrap();
    }
    let whole = |document: &SectionedDocument| {
        let mut out = vec![0; bytes.len()];
        document.fill_working(0, &mut out).unwrap();
        out
    };
    assert_eq!(whole(&ahead), whole(&direct));
    while let Some((offset, length)) = ahead.undo_span() {
        let originals = ahead.originals(offset, length).unwrap();
        let before = reads.load(SeqCst);
        assert!(ahead.undo_with(&originals).unwrap());
        assert_eq!(reads.load(SeqCst), before, "Undo read the file");
        assert!(direct.undo().unwrap());
        assert_eq!(whole(&ahead), whole(&direct));
    }
    assert!(!ahead.is_modified());
    // Pages that were not read ahead are refused, not guessed.
    let none = ahead.originals(0, 0).unwrap();
    assert!(ahead.set_bytes_with(0, &[0xEE], &none).is_err());
    assert!(!ahead.is_modified());
}
