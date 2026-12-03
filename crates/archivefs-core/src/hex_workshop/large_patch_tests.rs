//! Applying and exporting patches for large files, checked against the
//! in-memory patcher and against the edited view byte for byte.

use super::*;
use crate::hex_workshop::patch_export::PatchKind;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;

fn noise(seed: u64, length: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

/// The BPS number encoding (the specification's reference encoder).
fn var(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let x = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(x | 0x80);
            return out;
        }
        out.push(x);
        n -= 1;
    }
}

fn crc(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}

/// A BPS patch from raw actions, with a correct header and footer.
fn bps(source: &[u8], target: &[u8], actions: &[u8]) -> Vec<u8> {
    let mut patch = b"BPS1".to_vec();
    patch.extend(var(source.len() as u64));
    patch.extend(var(target.len() as u64));
    patch.extend(var(0));
    patch.extend_from_slice(actions);
    patch.extend(crc(source).to_le_bytes());
    patch.extend(crc(target).to_le_bytes());
    let own = crc(&patch);
    patch.extend(own.to_le_bytes());
    patch
}

fn signed(delta: i64) -> u64 {
    (delta.unsigned_abs() << 1) | u64::from(delta < 0)
}

fn leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("emuwiz-partial"))
        .collect()
}

struct Bench {
    dir: tempfile::TempDir,
    base: PathBuf,
}

fn bench(bytes: &[u8]) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("disc.bin");
    fs::write(&base, bytes).unwrap();
    Bench { dir, base }
}

impl Bench {
    fn source(&self) -> FileSource {
        FileSource::open(&self.base, &TrustedRoots::none()).unwrap()
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn apply(&self, patch: &Path, out: &str) -> Result<Applied, HexError> {
        apply_to_copy(
            &self.source(),
            patch,
            &TrustedRoots::none(),
            &self.dir.path().join(out),
            &Progress::new(),
        )
    }
}

#[test]
fn every_bps_action_matches_the_in_memory_patcher() {
    let source = noise(1, 9000);
    // SourceRead, TargetRead, SourceCopy back and forth, and a TargetCopy
    // overlapping what it writes (a run).
    let mut actions = Vec::new();
    actions.extend(var((100 - 1) << 2)); // SourceRead 100
    actions.extend(var(((5 - 1) << 2) | 1)); // TargetRead 5
    actions.extend_from_slice(b"HELLO");
    actions.extend(var(((300 - 1) << 2) | 2)); // SourceCopy 300 from 4000
    actions.extend(var(signed(4000)));
    actions.extend(var(((50 - 1) << 2) | 2)); // SourceCopy 50 from 10
    actions.extend(var(signed(10 - 4300)));
    actions.extend(var(((700 - 1) << 2) | 3)); // TargetCopy 700 from 102: overlaps
    actions.extend(var(signed(102)));
    actions.extend(var(((40 - 1) << 2) | 3)); // TargetCopy 40 from 0
    actions.extend(var(signed(-802)));
    let expected = {
        let mut target = Vec::new();
        target.extend_from_slice(&source[..100]);
        target.extend_from_slice(b"HELLO");
        target.extend_from_slice(&source[4000..4300]);
        target.extend_from_slice(&source[10..60]);
        for i in 0..700 {
            target.push(target[102 + i]);
        }
        for i in 0..40 {
            target.push(target[i]);
        }
        target
    };
    let patch = bps(&source, &expected, &actions);
    assert_eq!(
        standalone_patch::apply_bps(&source, &patch).unwrap(),
        expected
    );
    let bench = bench(&source);
    let path = bench.write("edits.bps", &patch);
    let applied = bench.apply(&path, "patched.bin").unwrap();
    assert_eq!(
        fs::read(bench.dir.path().join("patched.bin")).unwrap(),
        expected
    );
    assert_eq!(applied.format, LargePatchFormat::Bps);
    assert_eq!(applied.length, expected.len() as u64);
    assert_eq!(applied.sums, super::super::checksums::of(&expected));
    assert_eq!(
        fs::read(&bench.base).unwrap(),
        source,
        "the base was changed"
    );
}

#[test]
fn the_hex_workshops_own_bps_applies_to_a_copy() {
    let original = noise(2, 3 << 20);
    let bench = bench(&original);
    let mut document = SectionedDocument::open(&bench.base, &TrustedRoots::none()).unwrap();
    document.set_bytes(5, b"EMUWIZ").unwrap();
    document.set_bytes(2 << 20, &[0xAA; 7000]).unwrap();
    let patch = bench.dir.path().join("edits.bps");
    document
        .export_patch(PatchKind::Bps, &patch, &Progress::new())
        .unwrap();
    bench.apply(&patch, "patched.bin").unwrap();
    let mut expected = vec![0; original.len()];
    document.read_working(0, &mut expected).unwrap();
    assert_eq!(
        fs::read(bench.dir.path().join("patched.bin")).unwrap(),
        expected
    );
    assert_eq!(fs::read(&bench.base).unwrap(), original);
}

#[test]
fn a_patch_for_another_file_is_refused_and_nothing_is_left() {
    let original = noise(3, 1 << 20);
    let bench = bench(&original);
    let mut target = original.clone();
    target[9] ^= 1;
    let mut other = original.clone();
    other[100] ^= 1;
    let patch = crate::hex_workshop::patch_export::create(PatchKind::Bps, &other, &target);
    let patch = bench.write("edits.bps", &patch.unwrap());
    let error = bench.apply(&patch, "patched.bin").unwrap_err();
    assert!(error.to_string().contains("different version"), "{error}");
    assert!(!bench.dir.path().join("patched.bin").exists());
    assert!(leftovers(bench.dir.path()).is_empty());

    // The wrong size is named before anything is read.
    let short = crate::hex_workshop::patch_export::create(
        PatchKind::Bps,
        &original[..1000],
        &target[..1000],
    )
    .unwrap();
    let short = bench.write("short.bps", &short);
    let error = bench.apply(&short, "patched.bin").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("not the file the patch was made for"),
        "{error}"
    );
}

#[test]
fn a_damaged_patch_and_an_existing_name_are_refused() {
    let original = noise(4, 1 << 16);
    let bench = bench(&original);
    let mut target = original.clone();
    target[1] = 0;
    let mut patch =
        crate::hex_workshop::patch_export::create(PatchKind::Bps, &original, &target).unwrap();
    let path = bench.write("edits.bps", &patch);
    // An existing file is never replaced.
    let error = bench.apply(&path, "disc.bin").unwrap_err();
    assert!(matches!(error, HexError::DestinationExists(_)), "{error}");
    assert_eq!(fs::read(&bench.base).unwrap(), original);

    let middle = patch.len() / 2;
    patch[middle] ^= 0xFF;
    let path = bench.write("damaged.bps", &patch);
    assert!(bench.apply(&path, "patched.bin").is_err());
    assert!(!bench.dir.path().join("patched.bin").exists());
    assert!(leftovers(bench.dir.path()).is_empty());
}

#[test]
fn other_patch_formats_are_named_and_pointed_elsewhere() {
    let bench = bench(&noise(5, 4096));
    for (name, head) in [
        ("a.ips", &b"PATCHxxxxEOF"[..]),
        ("a.ups", b"UPS1xxxxxxxxxxxx"),
        ("a.ppf", b"PPF30xxxxxxxxxxx"),
        ("a.txt", b"hello there"),
    ] {
        let path = bench.write(name, head);
        let why = bench.apply(&path, "out.bin").unwrap_err().to_string();
        assert!(why.contains("BPS and xdelta"), "{why}");
        assert!(why.contains("512 MiB"), "{why}");
    }
}

#[test]
fn stopping_keeps_nothing() {
    let original = noise(6, 1 << 20);
    let bench = bench(&original);
    let mut target = original.clone();
    target[0] = !target[0];
    let patch =
        crate::hex_workshop::patch_export::create(PatchKind::Bps, &original, &target).unwrap();
    let path = bench.write("edits.bps", &patch);
    let progress = Progress::new();
    progress.cancel();
    let error = apply_to_copy(
        &bench.source(),
        &path,
        &TrustedRoots::none(),
        &bench.dir.path().join("patched.bin"),
        &progress,
    )
    .unwrap_err();
    assert!(matches!(error, HexError::Cancelled), "{error}");
    assert!(!bench.dir.path().join("patched.bin").exists());
    assert!(leftovers(bench.dir.path()).is_empty());
}

#[test]
fn too_little_free_space_is_refused_before_writing() {
    let original = noise(10, 1 << 20);
    let bench = bench(&original);
    let mut target = original.clone();
    target[7] ^= 0x40;
    let patch =
        crate::hex_workshop::patch_export::create(PatchKind::Bps, &original, &target).unwrap();
    let path = bench.write("edits.bps", &patch);
    super::super::sectioned::PRETEND_FREE.with(|free| free.set(Some(SPACE_MARGIN + 1000)));
    let error = bench.apply(&path, "patched.bin").unwrap_err();
    super::super::sectioned::PRETEND_FREE.with(|free| free.set(None));
    assert!(
        error.to_string().contains("not enough free space"),
        "{error}"
    );
    assert!(!bench.dir.path().join("patched.bin").exists());
    assert!(leftovers(bench.dir.path()).is_empty());
    assert_eq!(fs::read(&bench.base).unwrap(), original);
}

#[test]
fn a_long_short_distance_run_is_repeated_exactly() {
    // A run of one repeated byte (distance 1) and of a 3-byte pattern,
    // each longer than the 4 MiB write buffer.
    let source = noise(11, 64);
    let run = (SCAN_BYTES as u64) + 12345;
    let mut actions = Vec::new();
    actions.extend(var(((3 - 1) << 2) | 1)); // TargetRead "ABC"
    actions.extend_from_slice(b"ABC");
    actions.extend(var(((run - 1) << 2) | 3)); // TargetCopy from 0: ABCABC...
    actions.extend(var(signed(0)));
    actions.extend(var(((run - 1) << 2) | 3)); // TargetCopy from the last byte
    actions.extend(var(signed(2)));
    let mut expected = b"ABC".to_vec();
    for i in 0..run as usize {
        expected.push(expected[i]);
    }
    let last = expected.len() - 1;
    for i in 0..run as usize {
        expected.push(expected[last + i]);
    }
    let patch = bps(&source, &expected, &actions);
    assert_eq!(
        standalone_patch::apply_bps(&source, &patch).unwrap(),
        expected
    );
    let bench = bench(&source);
    let path = bench.write("runs.bps", &patch);
    bench.apply(&path, "patched.bin").unwrap();
    assert!(fs::read(bench.dir.path().join("patched.bin")).unwrap() == expected);
}

#[test]
fn an_xdelta_export_applies_back_to_the_edited_bytes() {
    if !xdelta_for_test("an_xdelta_export_applies_back_to_the_edited_bytes") {
        return;
    }
    let original = noise(7, 3 << 20);
    let bench = bench(&original);
    let mut document = SectionedDocument::open(&bench.base, &TrustedRoots::none()).unwrap();
    document.set_bytes(0, b"XD").unwrap();
    document.set_bytes((3 << 20) - 3, b"END").unwrap();
    let patch = bench.dir.path().join("edits.xdelta");
    document.export_xdelta(&patch, &Progress::new()).unwrap();
    assert!(fs::metadata(&patch).unwrap().len() < 64 * 1024);
    let applied = bench.apply(&patch, "patched.bin").unwrap();
    assert_eq!(applied.format, LargePatchFormat::Xdelta);
    let mut expected = vec![0; original.len()];
    document.read_working(0, &mut expected).unwrap();
    assert_eq!(
        fs::read(bench.dir.path().join("patched.bin")).unwrap(),
        expected
    );
    assert_eq!(applied.sums, super::super::checksums::of(&expected));
    assert_eq!(fs::read(&bench.base).unwrap(), original);

    // Applied to another file, xdelta3's own checksums refuse it.
    let other = bench.write("other.bin", &noise(8, 3 << 20));
    let source = FileSource::open(&other, &TrustedRoots::none()).unwrap();
    let error = apply_to_copy(
        &source,
        &patch,
        &TrustedRoots::none(),
        &bench.dir.path().join("wrong.bin"),
        &Progress::new(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("xdelta3"), "{error}");
    assert!(!bench.dir.path().join("wrong.bin").exists());
    assert!(leftovers(bench.dir.path()).is_empty());

    // Nothing to export without changes.
    let unchanged = SectionedDocument::open(&bench.base, &TrustedRoots::none()).unwrap();
    assert!(
        unchanged
            .export_xdelta(&bench.dir.path().join("none.xdelta"), &Progress::new())
            .is_err()
    );
}

/// A file past 4 GiB that is never really read beyond its first page.
struct Huge;

impl ByteSource for Huge {
    fn len(&self) -> u64 {
        MAX_DECLARED_OUTPUT_BYTES + 1
    }

    fn read_at(&self, _offset: u64, buffer: &mut [u8]) -> Result<(), HexError> {
        buffer.fill(0);
        Ok(())
    }
}

#[test]
fn an_xdelta_export_past_4_gib_is_refused_before_starting() {
    let mut document = SectionedDocument::from_source(Box::new(Huge)).unwrap();
    document.set_bytes(MAX_DECLARED_OUTPUT_BYTES, b"X").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let patch = dir.path().join("edits.xdelta");
    let error = document
        .export_xdelta(&patch, &Progress::new())
        .unwrap_err();
    assert!(error.to_string().contains("up to 4 GiB"), "{error}");
    assert!(!patch.exists());
    assert!(leftovers(dir.path()).is_empty());
}

fn sha256_file(path: &Path) -> String {
    let mut file = File::open(path).unwrap();
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 8 << 20];
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer).unwrap();
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The owner's acceptance demonstration: a disc-sized file past the
/// in-memory patcher's 512 MiB limit, edited at its start, middle and end,
/// exported as BPS and xdelta, and each patch applied to a new copy whose
/// SHA-256 must equal the edited view's. Run explicitly:
/// `cargo test -p archivefs-core --lib large_patch -- --ignored --nocapture`.
#[test]
#[ignore = "writes about 2 GiB; run on purpose"]
fn round_trip_past_the_in_memory_limit() {
    let length: u64 = 600 * 1024 * 1024;
    assert!(length > MAX_APPLY_BYTES);
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("disc.bin");
    {
        let file = File::create(&base).unwrap();
        let chunk = noise(9, 8 << 20);
        let mut at = 0;
        while at < length {
            file.write_all_at(&chunk, at).unwrap();
            at += chunk.len() as u64;
        }
        file.set_len(length).unwrap();
    }
    let original_sha = sha256_file(&base);
    let mut document = SectionedDocument::open(&base, &TrustedRoots::none()).unwrap();
    document.set_bytes(0x10, b"START").unwrap();
    document.set_bytes(length / 2, &[0x5A; 100_000]).unwrap();
    document
        .set_bytes(MAX_APPLY_BYTES + 12345, b"PAST-512-MIB")
        .unwrap();
    document.set_bytes(length - 4, b"END!").unwrap();
    let edited = document.checksums(false, &Progress::new()).unwrap();
    // The acceptance run needs both formats: no skipping xdelta here.
    let (tool, version) = xdelta_version().expect("the 600 MiB round trip needs xdelta3 on PATH");
    eprintln!("xdelta3: {} ({version})", tool.display());
    let formats = [("bps", None), ("xdelta", Some(()))];
    for (extension, xdelta) in formats {
        let patch = dir.path().join(format!("edits.{extension}"));
        let started = std::time::Instant::now();
        match xdelta {
            None => document
                .export_patch(PatchKind::Bps, &patch, &Progress::new())
                .unwrap(),
            Some(()) => document.export_xdelta(&patch, &Progress::new()).unwrap(),
        }
        let exported = started.elapsed();
        let out = dir.path().join(format!("patched-{extension}.bin"));
        let source = FileSource::open(&base, &TrustedRoots::none()).unwrap();
        let started = std::time::Instant::now();
        let applied = apply_to_copy(
            &source,
            &patch,
            &TrustedRoots::none(),
            &out,
            &Progress::new(),
        )
        .unwrap();
        let sha = sha256_file(&out);
        eprintln!(
            "{extension}: file {length} bytes, patch {} bytes, export {exported:.1?}, apply \
             {:.1?}; result sha256 {sha}; edited view sha256 {}",
            fs::metadata(&patch).unwrap().len(),
            started.elapsed(),
            edited.sha256
        );
        assert_eq!(applied.length, length);
        assert_eq!(applied.sums, edited);
        assert_eq!(sha, edited.sha256);
        fs::remove_file(&out).unwrap();
    }
    assert_eq!(sha256_file(&base), original_sha, "the original was changed");
    eprintln!("original sha256 {original_sha} unchanged");
}
