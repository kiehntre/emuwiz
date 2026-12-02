//! The original is read once and never written; every output is a new file.

use super::*;
use crate::standalone_patch::{apply_bps, apply_ips};
use std::fs;
use std::os::unix::fs::symlink;

fn fixture(bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.sav");
    fs::write(&path, bytes).unwrap();
    (dir, path)
}

#[test]
fn edits_change_only_the_working_copy() {
    let (_dir, path) = fixture(b"0123456789");
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    let mut document = HexDocument::open(&path, &TrustedRoots::none()).unwrap();
    assert_eq!(document.source(), Some(path.as_path()));
    document.set_bytes(2, b"AB").unwrap();
    document.set_bytes(9, b"Z").unwrap();
    assert_eq!(document.working(), b"01AB45678Z");
    assert_eq!(document.original(), b"0123456789");
    assert_eq!(document.changed_ranges(), vec![2..4, 9..10]);
    assert!(document.is_modified());
    assert_eq!(fs::read(&path).unwrap(), b"0123456789");
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
    assert_eq!(document.original_sha256(), sha256_hex(b"0123456789"));
}

#[test]
fn undo_takes_back_changes_in_reverse_order() {
    let mut document = HexDocument::from_bytes(b"aaaa".to_vec());
    document.set_bytes(0, b"bb").unwrap();
    document.set_bytes(1, b"cc").unwrap();
    document.set_bytes(1, b"cc").unwrap(); // no change, no history
    assert_eq!(document.working(), b"bcca");
    assert!(document.undo());
    assert_eq!(document.working(), b"bbaa");
    assert!(document.undo());
    assert_eq!(document.working(), b"aaaa");
    assert!(!document.undo());
    assert!(!document.is_modified());
}

#[test]
fn revert_all_returns_to_the_original() {
    let mut document = HexDocument::from_bytes(b"abc".to_vec());
    document.set_bytes(0, b"xyz").unwrap();
    document.revert_all();
    assert_eq!(document.working(), b"abc");
    assert!(!document.can_undo());
}

#[test]
fn edits_past_the_end_are_refused_and_change_nothing() {
    let mut document = HexDocument::from_bytes(b"abc".to_vec());
    assert_eq!(document.set_bytes(2, b"xy"), Err(HexError::OutOfRange));
    assert_eq!(document.set_bytes(3, b"x"), Err(HexError::OutOfRange));
    assert_eq!(
        document.set_bytes(usize::MAX, b"x"),
        Err(HexError::OutOfRange)
    );
    assert_eq!(document.working(), b"abc");
    assert!(!document.can_undo());
}

#[test]
fn a_symbolic_link_is_not_opened() {
    let (dir, path) = fixture(b"data");
    let link = dir.path().join("link.sav");
    symlink(&path, &link).unwrap();
    assert_eq!(
        HexDocument::open(&link, &TrustedRoots::none()).unwrap_err(),
        HexError::NotAFile(link)
    );
}

#[test]
fn a_symbolic_link_inside_a_trusted_library_is_followed() {
    let (dir, path) = fixture(b"data");
    let link = dir.path().join("link.sav");
    symlink(&path, &link).unwrap();
    let trusted = TrustedRoots::from_paths([dir.path()]);
    let document = HexDocument::open(&link, &trusted).unwrap();
    assert_eq!(document.original(), b"data");
}

#[test]
fn folders_and_pipes_are_not_opened_and_a_pipe_does_not_hang() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        HexDocument::open(dir.path(), &TrustedRoots::none()),
        Err(HexError::NotAFile(_) | HexError::Io(_))
    ));
    let fifo = dir.path().join("pipe");
    let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert_eq!(
        HexDocument::open(&fifo, &TrustedRoots::none()).unwrap_err(),
        HexError::NotAFile(fifo)
    );
}

#[test]
fn files_over_the_limit_are_refused_before_reading() {
    let (_dir, path) = fixture(b"");
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(MAX_DOCUMENT_BYTES + 1)
        .unwrap();
    assert_eq!(
        HexDocument::open(&path, &TrustedRoots::none()).unwrap_err(),
        HexError::TooLarge(MAX_DOCUMENT_BYTES + 1)
    );
}

#[test]
fn save_copy_creates_a_new_file_and_never_replaces_one() {
    let (dir, path) = fixture(b"original");
    let mut document = HexDocument::open(&path, &TrustedRoots::none()).unwrap();
    document.set_bytes(0, b"O").unwrap();
    assert_eq!(
        document.save_copy(&path).unwrap_err(),
        HexError::DestinationExists(path.clone())
    );
    let link = dir.path().join("dangling");
    symlink(dir.path().join("nowhere"), &link).unwrap();
    assert_eq!(
        document.save_copy(&link).unwrap_err(),
        HexError::DestinationExists(link)
    );
    assert!(!dir.path().join("nowhere").exists());
    let copy = dir.path().join("edited.sav");
    document.save_copy(&copy).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"Original");
    assert_eq!(fs::read(&path).unwrap(), b"original");
}

#[test]
fn exported_patches_rebuild_the_working_copy() {
    let (dir, path) = fixture(b"The quick brown fox");
    let mut document = HexDocument::open(&path, &TrustedRoots::none()).unwrap();
    document.set_bytes(10, b"green").unwrap();
    for (kind, name) in [(PatchKind::Ips, "e.ips"), (PatchKind::Bps, "e.bps")] {
        let out = dir.path().join(name);
        document.export_patch(kind, &out).unwrap();
        let patch = fs::read(&out).unwrap();
        let rebuilt = match kind {
            PatchKind::Ips => apply_ips(document.original(), &patch),
            PatchKind::Bps => apply_bps(document.original(), &patch),
        }
        .unwrap();
        assert_eq!(rebuilt, document.working());
        assert_eq!(
            document.export_patch(kind, &out).unwrap_err(),
            HexError::DestinationExists(out)
        );
    }
}

#[test]
fn an_unchanged_document_exports_no_patch_and_creates_no_file() {
    let (dir, path) = fixture(b"same");
    let document = HexDocument::open(&path, &TrustedRoots::none()).unwrap();
    let out = dir.path().join("none.ips");
    assert_eq!(
        document.export_patch(PatchKind::Ips, &out).unwrap_err(),
        HexError::Patch(PatchExportError::NoChanges)
    );
    assert!(!out.exists());
}
