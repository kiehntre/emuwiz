use std::path::{Path, PathBuf};

use super::{EXECUTABLE_BUDGET, xbox, xbox360};
use crate::xdvdfs_traversal::test_support::synthetic_single_root_file_image;

/// A `default.xbe` header: `signature` stands for the build's own signed
/// bytes, which differ between builds of one title.
fn xbe(title: u32, version: u32, disc: u32, signature: u8) -> Vec<u8> {
    let mut x = vec![0u8; 0x1000];
    x[..4].copy_from_slice(b"XBEH");
    x[4..0x104].fill(signature);
    x[0x104..0x108].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    x[0x108..0x10C].copy_from_slice(&0x1000u32.to_le_bytes());
    x[0x118..0x11C].copy_from_slice(&0x0001_0184u32.to_le_bytes());
    let c = 0x184;
    x[c + 8..c + 12].copy_from_slice(&title.to_le_bytes());
    for (n, unit) in "Robin Hood".encode_utf16().enumerate() {
        x[c + 12 + 2 * n..c + 14 + 2 * n].copy_from_slice(&unit.to_le_bytes());
    }
    x[c + 0xA0..c + 0xA4].copy_from_slice(&1u32.to_le_bytes());
    x[c + 0xA8..c + 0xAC].copy_from_slice(&disc.to_le_bytes());
    x[c + 0xAC..c + 0xB0].copy_from_slice(&version.to_le_bytes());
    // Code after the headers: never part of the key.
    x.extend(std::iter::repeat_n(0xCC, 0x4000));
    x
}

/// A `default.xex` header with its execution information.
fn xex(title: u32, media: u32, version: u32, signature: u8) -> Vec<u8> {
    let mut x = vec![0u8; 0x800];
    x[..4].copy_from_slice(b"XEX2");
    x[8..12].copy_from_slice(&0x800u32.to_be_bytes());
    x[0x14..0x18].copy_from_slice(&1u32.to_be_bytes());
    x[0x18..0x1C].copy_from_slice(&0x0004_0006u32.to_be_bytes());
    x[0x1C..0x20].copy_from_slice(&0x100u32.to_be_bytes());
    x[0x100..0x104].copy_from_slice(&media.to_be_bytes());
    x[0x104..0x108].copy_from_slice(&version.to_be_bytes());
    x[0x108..0x10C].copy_from_slice(&0x2000_0000u32.to_be_bytes());
    x[0x10C..0x110].copy_from_slice(&title.to_be_bytes());
    x[0x112] = 1;
    x[0x113] = 1;
    x[0x400..0x500].fill(signature);
    x.extend(std::iter::repeat_n(0xCC, 0x4000));
    x
}

/// An STFS package header (Xbox Live Arcade).
fn package(title: u32, media: u32, version: u32, signature: u8) -> Vec<u8> {
    let mut p = vec![0u8; 0x2000];
    p[..4].copy_from_slice(b"LIVE");
    p[4..0x104].fill(signature);
    p[0x354..0x358].copy_from_slice(&media.to_be_bytes());
    p[0x358..0x35C].copy_from_slice(&version.to_be_bytes());
    p[0x360..0x364].copy_from_slice(&title.to_be_bytes());
    p[0x366] = 1;
    p.extend(std::iter::repeat_n(0xEE, 0x10000));
    p
}

fn disc(dir: &Path, name: &str, file: &str, content: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, synthetic_single_root_file_image(file, content)).unwrap();
    path
}

/// Bytes this thread has read through system calls so far.
fn read_so_far() -> u64 {
    let io = std::fs::read_to_string("/proc/thread-self/io").unwrap();
    io.lines()
        .find_map(|l| l.strip_prefix("rchar: "))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

const ROBIN: u32 = 0x4343_000C;

#[test]
fn copies_of_one_xbox_build_share_a_key_and_other_builds_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let one = xbox(&disc(
        dir.path(),
        "Robin.iso",
        "default.xbe",
        &xbe(ROBIN, 1, 0, 0xA1),
    ))
    .unwrap();
    let copy = xbox(&disc(
        dir.path(),
        "robin (copy).xiso",
        "default.xbe",
        &xbe(ROBIN, 1, 0, 0xA1),
    ))
    .unwrap();
    assert_eq!(one, copy);
    assert!(
        one.canonical
            .starts_with("disc:xbox|4343000C|ver=00000001|disc=0|"),
        "{}",
        one.canonical
    );
    assert!(one.how.contains("4343000C"), "{}", one.how);
    // The same title id in another version, another build or on another
    // disc is another key: its addresses may differ.
    for other in [
        xbe(ROBIN, 2, 0, 0xA1),
        xbe(ROBIN, 1, 0, 0xB2),
        xbe(ROBIN, 1, 1, 0xA1),
    ] {
        let key = xbox(&disc(dir.path(), "other.iso", "default.xbe", &other)).unwrap();
        assert_ne!(key, one);
        assert_ne!(key.sha256(), one.sha256());
    }
}

#[test]
fn an_xbox_disc_without_its_executable_explains_why_it_has_no_key() {
    let dir = tempfile::tempdir().unwrap();
    let no_xbe = xbox(&disc(dir.path(), "a.iso", "readme.txt", b"hello")).unwrap_err();
    assert!(no_xbe.contains("default.xbe"), "{no_xbe}");
    let plain = dir.path().join("plain.iso");
    std::fs::write(&plain, vec![0u8; 0x20000]).unwrap();
    assert!(xbox(&plain).unwrap_err().contains("not an Xbox disc image"));
    let mut broken = xbe(ROBIN, 1, 0, 0xA1);
    broken[0x108..0x10C].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    let refused = xbox(&disc(dir.path(), "b.iso", "default.xbe", &broken)).unwrap_err();
    assert!(refused.contains("header could not be read"), "{refused}");
}

/// Remote-backed storage costs per byte read: the key of a disc image of
/// several gigabytes must read about what a small one does. A sparse
/// 8 GiB image stands in for a big disc (nothing is stored for its holes).
#[test]
fn keying_a_big_disc_image_reads_only_its_directory_and_executable_headers() {
    let dir = tempfile::tempdir().unwrap();
    let path = disc(
        dir.path(),
        "big.iso",
        "default.xbe",
        &xbe(ROBIN, 1, 0, 0xA1),
    );
    let small = xbox(&path).unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(8 << 30).unwrap();
    drop(file);
    let before = read_so_far();
    let big = xbox(&path).unwrap();
    let read = read_so_far() - before;
    assert_eq!(big, small);
    assert!(read < (EXECUTABLE_BUDGET as u64) * 2, "read {read} bytes");

    let path = disc(
        dir.path(),
        "big360.iso",
        "default.xex",
        &xex(0x5841_1252, 0x1111, 1, 1),
    );
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(8 << 30).unwrap();
    drop(file);
    let before = read_so_far();
    xbox360(&path).unwrap();
    assert!(read_so_far() - before < (EXECUTABLE_BUDGET as u64) * 2);
}

#[test]
fn xbox_360_discs_are_keyed_by_title_media_version_and_executable() {
    let dir = tempfile::tempdir().unwrap();
    let one = xbox360(&disc(
        dir.path(),
        "a.iso",
        "default.xex",
        &xex(0x4D53_07E6, 0xAAAA, 3, 1),
    ))
    .unwrap();
    let copy = xbox360(&disc(
        dir.path(),
        "b.iso",
        "default.xex",
        &xex(0x4D53_07E6, 0xAAAA, 3, 1),
    ))
    .unwrap();
    assert_eq!(one, copy);
    assert!(
        one.canonical
            .starts_with("disc:xbox360|4D5307E6|media=0000AAAA|ver=00000003|"),
        "{}",
        one.canonical
    );
    for other in [
        xex(0x4D53_07E6, 0xBBBB, 3, 1),
        xex(0x4D53_07E6, 0xAAAA, 4, 1),
        xex(0x4D53_07E6, 0xAAAA, 3, 2),
    ] {
        assert_ne!(
            xbox360(&disc(dir.path(), "c.iso", "default.xex", &other)).unwrap(),
            one
        );
    }
    let none = xbox360(&disc(
        dir.path(),
        "d.iso",
        "default.xbe",
        &xbe(ROBIN, 1, 0, 1),
    ))
    .unwrap_err();
    assert!(none.contains("default.xex"), "{none}");
}

#[test]
fn xbox_360_packages_are_keyed_by_their_own_header() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, bytes: Vec<u8>| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let one = xbox360(&write("neon", package(0x5841_1252, 0x7777, 0, 9))).unwrap();
    let copy = xbox360(&write("neon-copy", package(0x5841_1252, 0x7777, 0, 9))).unwrap();
    assert_eq!(one, copy);
    assert!(
        one.canonical
            .starts_with("pkg:xbox360|58411252|media=00007777|ver=00000000|")
    );
    assert_ne!(
        xbox360(&write("update", package(0x5841_1252, 0x7777, 1, 9))).unwrap(),
        one
    );
    assert_ne!(
        xbox360(&write("resigned", package(0x5841_1252, 0x7777, 0, 8))).unwrap(),
        one
    );
    let refused = xbox360(&write("nothing", package(0, 0x7777, 0, 9))).unwrap_err();
    assert!(refused.contains("names no game"), "{refused}");
}
