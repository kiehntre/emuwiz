use super::*;
use std::os::unix::fs::PermissionsExt;

const COMMIT: &str = "137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1";

/// NativeFormat string: one `2 × length` byte, then the text.
fn encoded(text: &str) -> Vec<u8> {
    assert!(text.len() < 64);
    let mut out = vec![(text.len() * 2) as u8];
    out.extend_from_slice(text.as_bytes());
    out
}

fn attributes(copyright: &str, version: &str) -> Vec<u8> {
    let mut out = encoded(copyright);
    out.extend(encoded(version));
    out.extend(encoded(&format!("{version}+{COMMIT}")));
    out
}

/// A synthetic ELF-headed file (never executed) with `payload` at `offset`.
fn fixture(dir: &Path, payload: &[u8], offset: usize) -> PathBuf {
    let mut bytes = b"\x7fELF".to_vec();
    bytes.resize(offset, 0x41);
    bytes.extend_from_slice(payload);
    bytes.extend(std::iter::repeat_n(0x42, 1000));
    let path = dir.join("Mesen");
    std::fs::write(&path, bytes).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::canonicalize(path).unwrap()
}

#[test]
fn the_embedded_mesen_2_version_is_read_without_running_anything() {
    let t = tempfile::tempdir().unwrap();
    let exe = fixture(t.path(), &attributes("(C) 2014-2025 Sour", "2.1.1"), 5000);
    let evidence = read_embedded_mesen_version(&exe).unwrap();
    assert_eq!(evidence.version, "2.1.1");
    assert_eq!(evidence.source, VersionSource::SelfReportedEmbeddedMetadata);
    assert_eq!(evidence.executable, exe);
    assert!(is_supported(&evidence));
    assert!(evidence.bytes_match(&exe));
}

#[test]
fn a_sequence_split_across_read_chunks_is_still_found() {
    let t = tempfile::tempdir().unwrap();
    // 64 KiB read chunks: put the boundary inside the informational string.
    let exe = fixture(
        t.path(),
        &attributes("(C) 2014-2025 Sour", "2.0.3"),
        64 * 1024 - 30,
    );
    assert_eq!(read_embedded_mesen_version(&exe).unwrap().version, "2.0.3");
}

#[test]
fn another_major_version_is_read_but_not_supported() {
    let t = tempfile::tempdir().unwrap();
    let exe = fixture(t.path(), &attributes("(C) 2014-2019 Sour", "0.9.9"), 100);
    let evidence = read_embedded_mesen_version(&exe).unwrap();
    assert_eq!(evidence.version, "0.9.9");
    assert!(!is_supported(&evidence));
}

#[test]
fn missing_foreign_or_ambiguous_version_information_is_no_evidence() {
    let t = tempfile::tempdir().unwrap();
    // Nothing embedded.
    let exe = fixture(t.path(), b"no metadata here", 100);
    assert!(read_embedded_mesen_version(&exe).is_err());
    // Another program's attributes (not Mesen's author).
    let exe = fixture(t.path(), &attributes("(C) Someone Else", "2.1.1"), 100);
    assert!(read_embedded_mesen_version(&exe).is_err());
    // A bare "Mesen 2.1.1" string is not the attribute sequence.
    let exe = fixture(t.path(), b"Mesen 2.1.1", 100);
    assert!(read_embedded_mesen_version(&exe).is_err());
    // Wrong length prefix.
    let mut broken = attributes("(C) 2014-2025 Sour", "2.1.1");
    let last_prefix = broken.len() - (COMMIT.len() + 7);
    broken[last_prefix] ^= 2;
    let exe = fixture(t.path(), &broken, 100);
    assert!(read_embedded_mesen_version(&exe).is_err());
    // Two disagreeing versions.
    let mut two = attributes("(C) 2014-2025 Sour", "2.1.1");
    two.extend(vec![0; 2000]);
    two.extend(attributes("(C) 2014-2025 Sour", "2.0.0"));
    let exe = fixture(t.path(), &two, 100);
    assert!(
        read_embedded_mesen_version(&exe)
            .unwrap_err()
            .contains("more than one")
    );
}

#[test]
fn a_script_or_symlink_is_refused_before_anything_is_read() {
    let t = tempfile::tempdir().unwrap();
    let script = t.path().join("Mesen");
    let mut bytes = b"#!/bin/sh\n".to_vec();
    bytes.extend(attributes("(C) 2014-2025 Sour", "2.1.1"));
    std::fs::write(&script, bytes).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(read_embedded_mesen_version(&script).is_err());
    let real = tempfile::tempdir().unwrap();
    let target = fixture(real.path(), &attributes("(C) 2014-2025 Sour", "2.1.1"), 100);
    let link = t.path().join("linked");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(read_embedded_mesen_version(&link).is_err());
}

#[test]
fn the_store_keeps_one_check_per_file_and_ignores_stale_ones() {
    let t = tempfile::tempdir().unwrap();
    let exe = fixture(t.path(), &attributes("(C) 2014-2025 Sour", "2.1.1"), 100);
    let store = t.path().join("config/mesen_version_evidence.json");
    assert!(load_version_store(&store).unwrap().is_empty());
    record_version_evidence(&store, read_embedded_mesen_version(&exe).unwrap()).unwrap();
    record_version_evidence(&store, read_embedded_mesen_version(&exe).unwrap()).unwrap();
    let entries = load_version_store(&store).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(current_evidence(&entries, &exe).is_some());

    let mut roots = MesenProfileDiscoveryRoots {
        home: t.path().into(),
        xdg_config_home: t.path().join("xdg"),
        explicit_configuration_roots: vec![],
        explicit_executables: vec![],
        known_version_outputs: BTreeMap::new(),
    };
    apply_version_evidence(&mut roots, &entries);
    assert_eq!(
        roots
            .known_version_outputs
            .get(&exe)
            .and_then(|output| crate::patch_manager::parse_mesen_version(output))
            .as_deref(),
        Some("2.1.1")
    );

    // The file changes: the record no longer applies anywhere.
    let other = tempfile::tempdir().unwrap();
    let replacement = fixture(
        other.path(),
        &attributes("(C) 2014-2025 Sour", "2.1.2"),
        300,
    );
    std::fs::rename(replacement, &exe).unwrap();
    assert!(current_evidence(&entries, &exe).is_none());
    let mut roots = MesenProfileDiscoveryRoots {
        known_version_outputs: BTreeMap::new(),
        ..roots
    };
    apply_version_evidence(&mut roots, &entries);
    assert!(roots.known_version_outputs.is_empty());

    // A malformed record is an error, never an empty store.
    std::fs::write(&store, b"not json").unwrap();
    assert!(load_version_store(&store).is_err());
}

/// Real-binary check, run only when `EMUWIZ_REAL_MESEN` names an official
/// Mesen 2 Linux executable. It is read, never executed.
#[test]
#[ignore = "needs a real Mesen 2 executable in EMUWIZ_REAL_MESEN"]
fn real_mesen_executable_reports_its_embedded_version() {
    let Some(path) = std::env::var_os("EMUWIZ_REAL_MESEN") else {
        return;
    };
    let evidence = read_embedded_mesen_version(Path::new(&path)).unwrap();
    assert!(is_supported(&evidence), "{evidence:?}");
    eprintln!(
        "real Mesen: version {} sha256 {}",
        evidence.version, evidence.sha256
    );
}

#[test]
fn a_read_whose_record_cannot_be_written_is_still_used_and_not_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = root.join("config/Mesen2");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(
        profile.join("settings.json"),
        r#"{"Version":"2.1.1","Preferences":{"SingleInstance":false}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    let exe = fixture(
        &root.join("bin"),
        &attributes("(C) 2014-2025 Sour", "2.1.1"),
        4096,
    );
    let roots = MesenProfileDiscoveryRoots {
        home: root.clone(),
        xdg_config_home: root.join("config"),
        explicit_configuration_roots: vec![profile],
        explicit_executables: vec![exe.clone()],
        known_version_outputs: std::collections::BTreeMap::new(),
    };
    // The record's place is a directory: writing it fails.
    let store_path = root.join("store");
    std::fs::create_dir(&store_path).unwrap();
    let mut store = Vec::new();
    let failures = refresh_missing_evidence(&roots, &mut store, Some(&store_path), true);
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(current_evidence(&store, &exe).unwrap().version, "2.1.1");
    // The next refresh is answered too (from memory for the unchanged file).
    let mut again = Vec::new();
    let failures = refresh_missing_evidence(&roots, &mut again, Some(&store_path), true);
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(current_evidence(&again, &exe).unwrap().version, "2.1.1");
}
