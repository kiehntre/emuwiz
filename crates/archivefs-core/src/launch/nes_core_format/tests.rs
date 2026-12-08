//! Synthetic files only; no real ROM, core or library is read.
use super::*;
use std::io::Write;
use std::path::Path;

/// A 16-byte NES 2.0 header followed by cartridge bytes.
fn headered() -> Vec<u8> {
    let mut bytes = b"NES\x1a\x02\x01\x02\x08".to_vec();
    bytes.resize(16, 0);
    bytes.extend_from_slice(&[0xa5; 64]);
    bytes
}

/// A dump with its header removed (the No-Intro headerless form).
fn headerless() -> Vec<u8> {
    vec![0x78; 80]
}

fn write_zip(dir: &Path, member: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join("Game.zip");
    let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file(member, options).unwrap();
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap();
    path
}

fn genuine_core(dir: &Path) -> PathBuf {
    let core = dir.join("nestopia_libretro.so");
    std::fs::write(&core, b"stub").unwrap();
    core
}

/// `nestopia_libretro.so` as many distributions ship it: a link to Mesen.
fn mesen_under_nestopia_name(dir: &Path) -> PathBuf {
    let mesen = dir.join("mesen_libretro.so");
    std::fs::write(&mesen, b"stub").unwrap();
    let link = dir.join("nestopia_libretro.so");
    std::os::unix::fs::symlink(&mesen, &link).unwrap();
    link
}

#[test]
fn only_a_nes_header_unif_or_disk_system_image_counts_as_headered() {
    assert!(has_cartridge_header(&headered()));
    assert!(has_cartridge_header(b"UNIF\x08\0\0\0"));
    assert!(has_cartridge_header(b"FDS\x1a\x02"));
    assert!(!has_cartridge_header(&headerless()));
    assert!(!has_cartridge_header(b"NES"));
}

#[test]
fn genuine_nestopia_is_told_apart_from_mesen_under_its_name() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!is_genuine_nestopia(&dir.path().join("missing.so")));
    let genuine = dir.path().join("genuine");
    std::fs::create_dir(&genuine).unwrap();
    assert!(is_genuine_nestopia(&genuine_core(&genuine)));
    let linked = dir.path().join("linked");
    std::fs::create_dir(&linked).unwrap();
    assert!(!is_genuine_nestopia(&mesen_under_nestopia_name(&linked)));
}

/// The owner's case: a zipped headerless dump with the genuine core. This is
/// what used to read Ready to play and then end without showing the game.
#[test]
fn a_zipped_headerless_dump_cannot_start_in_the_genuine_nestopia() {
    let dir = tempfile::tempdir().unwrap();
    let core = genuine_core(dir.path());
    let zip = write_zip(dir.path(), "Game.unh", &headerless());
    assert!(nestopia_cannot_start(&core, "NES", &zip));
}

#[test]
fn a_headerless_nes_member_is_found_by_its_bytes_not_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let core = genuine_core(dir.path());
    let zip = write_zip(dir.path(), "Game.nes", &headerless());
    assert!(nestopia_cannot_start(&core, "NES", &zip));
}

#[test]
fn a_headered_game_is_left_ready() {
    let dir = tempfile::tempdir().unwrap();
    let core = genuine_core(dir.path());
    let zip = write_zip(dir.path(), "Game.nes", &headered());
    assert!(!nestopia_cannot_start(&core, "NES", &zip));
    let loose = dir.path().join("Loose.nes");
    std::fs::write(&loose, headered()).unwrap();
    assert!(!nestopia_cannot_start(&core, "NES", &loose));
}

#[test]
fn a_loose_headerless_file_cannot_start_in_the_genuine_nestopia() {
    let dir = tempfile::tempdir().unwrap();
    let core = genuine_core(dir.path());
    let loose = dir.path().join("Loose.unh");
    std::fs::write(&loose, headerless()).unwrap();
    assert!(nestopia_cannot_start(&core, "NES", &loose));
}

#[test]
fn mesen_under_the_nestopia_name_and_other_systems_are_never_refused() {
    let dir = tempfile::tempdir().unwrap();
    let linked = dir.path().join("linked");
    std::fs::create_dir(&linked).unwrap();
    let mesen = mesen_under_nestopia_name(&linked);
    let zip = write_zip(dir.path(), "Game.unh", &headerless());
    assert!(!nestopia_cannot_start(&mesen, "NES", &zip));
    let core = genuine_core(dir.path());
    assert!(!nestopia_cannot_start(&core, "SNES", &zip));
}

/// A file that cannot be read or judged is never refused on a guess.
#[test]
fn an_unreadable_or_unrecognised_file_is_left_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let core = genuine_core(dir.path());
    assert!(!nestopia_cannot_start(
        &core,
        "NES",
        &dir.path().join("missing.zip")
    ));
    let fds = dir.path().join("Disk.fds");
    std::fs::write(&fds, headerless()).unwrap();
    assert!(!nestopia_cannot_start(&core, "NES", &fds));
    let two = dir.path().join("two");
    std::fs::create_dir(&two).unwrap();
    let path = two.join("Game.zip");
    let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    for name in ["a.nes", "b.nes"] {
        writer.start_file(name, options).unwrap();
        writer.write_all(&headerless()).unwrap();
    }
    writer.finish().unwrap();
    assert!(!nestopia_cannot_start(&core, "NES", &path));
}

/// The UI thread's lookup opens nothing: a headerless dump nobody has checked
/// yet reads as "not refused" even though reading it would refuse it, and the
/// background check's answer is then found.
#[test]
fn the_cached_lookup_reads_no_file_and_finds_the_background_answer() {
    let dir = tempfile::tempdir().unwrap();
    let core = genuine_core(dir.path());
    let zip = write_zip(dir.path(), "Game.unh", &headerless());
    assert!(!nestopia_cannot_start_cached(&core, "NES", &zip));
    assert!(nestopia_cannot_start(&core, "NES", &zip));
    assert!(nestopia_cannot_start_cached(&core, "NES", &zip));
    // A different game or core is not answered by it.
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let other = write_zip(&elsewhere, "Game.unh", &headerless());
    assert!(!nestopia_cannot_start_cached(&core, "NES", &other));
    assert!(!nestopia_cannot_start_cached(&core, "SNES", &zip));
    // A fixed file is judged again by the next background check.
    std::fs::remove_file(&zip).unwrap();
    let fixed = write_zip(dir.path(), "Game.nes", &headered());
    assert_eq!(fixed, zip);
    assert!(!nestopia_cannot_start(&core, "NES", &zip));
    assert!(!nestopia_cannot_start_cached(&core, "NES", &zip));
}
