use std::io::Write as _;

use super::*;

/// A ZIP the way PCSX2 writes its states: members stored as Zstandard
/// streams (method 93), or plain (method 0).
fn state(members: &[(&str, u16, &[u8], u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, method, stored, plain_len) in members {
        let offset = out.len() as u32;
        let head = |signature: u32, extra: &[u8]| {
            let mut h = signature.to_le_bytes().to_vec();
            h.extend_from_slice(extra);
            h.extend_from_slice(&[20, 0, 0, 0]); // version needed, flags
            h.extend_from_slice(&method.to_le_bytes());
            h.extend_from_slice(&[0; 4]); // time, date
            h.extend_from_slice(&0u32.to_le_bytes()); // CRC (raw reads do not check it)
            h.extend_from_slice(&(stored.len() as u32).to_le_bytes());
            h.extend_from_slice(&plain_len.to_le_bytes());
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&[0, 0]); // extra length
            h
        };
        out.extend(head(0x0403_4b50, &[]));
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(stored);
        central.extend(head(0x0201_4b50, &[20, 0]));
        central.extend_from_slice(&[0; 12]); // comment, disk, attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let start = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out
}

fn zstd(plain: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(plain, ruzstd::encoding::CompressionLevel::Fastest)
}

fn file(dir: &Path, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join("SCUS-97472 (C19A374E).09.p2s");
    std::fs::File::create(&path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
    path
}

fn memory() -> Vec<u8> {
    let mut memory = vec![0u8; EE_RAM as usize];
    memory[0] = 0x11;
    memory[0x13_3918] = 0xE0;
    memory[EE_RAM as usize - 1] = 0x99;
    memory
}

const VERSION: (&str, u16, &[u8], u32) = (VERSION_MEMBER, 0, &[0; 4], 4);

#[test]
fn main_memory_is_read_from_a_state_as_pcsx2_writes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let plain = memory();
    let stored = zstd(&plain);
    let path = file(
        tmp.path(),
        &state(&[VERSION, (MEMORY_MEMBER, 93, &stored, EE_RAM)]),
    );
    assert_eq!(ee_memory(&path).unwrap(), plain);
}

#[test]
fn a_plain_member_is_read_too() {
    let tmp = tempfile::tempdir().unwrap();
    let plain = memory();
    let path = file(
        tmp.path(),
        &state(&[VERSION, (MEMORY_MEMBER, 0, &plain, EE_RAM)]),
    );
    assert_eq!(ee_memory(&path).unwrap(), plain);
}

#[test]
fn anything_that_is_not_32_mib_of_a_pcsx2_state_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let plain = memory();
    let stored = zstd(&plain);
    let short = zstd(&plain[..0x100_0000]);
    let long = zstd(&[plain.as_slice(), &[0; 8]].concat());
    let refused = |bytes: Vec<u8>| ee_memory(&file(tmp.path(), &bytes)).unwrap_err();
    // No version record: some other ZIP.
    assert!(refused(state(&[(MEMORY_MEMBER, 93, &stored, EE_RAM)])).contains("version"));
    assert!(refused(state(&[VERSION])).contains("no main memory"));
    // The size the ZIP claims, and the size that really comes out.
    assert!(refused(state(&[VERSION, (MEMORY_MEMBER, 93, &short, 0x100_0000)])).contains("32 MiB"));
    assert!(refused(state(&[VERSION, (MEMORY_MEMBER, 93, &short, EE_RAM)])).contains("32 MiB"));
    assert!(refused(state(&[VERSION, (MEMORY_MEMBER, 93, &long, EE_RAM)])).contains("32 MiB"));
    // Not a Zstandard stream.
    assert!(
        refused(state(&[
            VERSION,
            (MEMORY_MEMBER, 93, b"not zstd at all", EE_RAM)
        ]))
        .contains("cannot be read")
    );
    assert!(refused(b"not a zip".to_vec()).contains("not a PCSX2 save state"));
}

#[test]
fn a_link_is_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let plain = memory();
    let real = file(
        tmp.path(),
        &state(&[VERSION, (MEMORY_MEMBER, 0, &plain, EE_RAM)]),
    );
    let link = tmp.path().join("link.p2s");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(ee_memory(&link).is_err());
}
