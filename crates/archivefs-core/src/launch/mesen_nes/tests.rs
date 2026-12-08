use super::*;
use crate::patch_manager::*;
use std::collections::BTreeMap;
use tempfile::tempdir;
fn profile(root: &Path) -> MesenProfile {
    let config_path = root.join("settings.json");
    MesenProfile {
        profile_id: "fixture".into(),
        installation_type: MesenInstallationType::Explicit,
        configuration_path: root.into(),
        config_path: config_path.clone(),
        config: MesenConfigInspection {
            path: config_path,
            exists: true,
            readable: true,
            oversized: false,
        },
        eligible: true,
        blocker: None,
        executable_candidates: vec![],
    }
}
#[test]
fn filenames_and_size_never_verify_fds_firmware() {
    let d = tempdir().unwrap();
    let p = profile(d.path());
    let fds = d.path().join("game.fds");
    assert_eq!(
        inspect_mesen_nes_firmware(&p, &fds).firmware,
        FirmwareReadiness::Missing
    );
    std::fs::create_dir(d.path().join("Firmware")).unwrap();
    for name in ["disksys.rom", "FdsBios.bin"] {
        std::fs::write(d.path().join("Firmware").join(name), vec![0; 8192]).unwrap();
    }
    let state = inspect_mesen_nes_firmware(&p, &fds);
    assert_eq!(state.firmware, FirmwareReadiness::PresentUnverified);
    assert!(state.firmware_sha256.is_none());
    assert!(state.detail.contains("disksys.rom"));
    std::fs::remove_file(d.path().join("Firmware/disksys.rom")).unwrap();
    assert!(
        inspect_mesen_nes_firmware(&p, &fds)
            .detail
            .contains("FdsBios.bin")
    );
    assert_eq!(
        inspect_mesen_nes_firmware(&p, &d.path().join("game.nes")).firmware,
        FirmwareReadiness::NotRequired
    );
}
#[test]
fn configuration_binding_and_forwarding_are_checked() {
    let d = tempdir().unwrap();
    let root = d.path().join("config/Mesen2");
    std::fs::create_dir_all(&root).unwrap();
    let p = profile(&root);
    let exe = d.path().join("Mesen");
    let roots = MesenProfileDiscoveryRoots {
        home: d.path().into(),
        xdg_config_home: d.path().join("config"),
        explicit_configuration_roots: vec![],
        explicit_executables: vec![],
        known_version_outputs: BTreeMap::new(),
    };
    for bytes in [
        "{",
        "null",
        "{}",
        r#"{"Preferences":{"SingleInstance":true}}"#,
        r#"{"Preferences":{"SingleInstance":"false"}}"#,
    ] {
        std::fs::write(&p.config_path, bytes).unwrap();
        assert!(validate_mesen_profile_binding(&p, &roots, &exe).is_err());
    }
    std::fs::write(
        &p.config_path,
        r#"{"Preferences":{"SingleInstance":false}}"#,
    )
    .unwrap();
    assert!(validate_mesen_profile_binding(&p, &roots, &exe).is_ok());
    std::fs::write(d.path().join("settings.json"), "{}").unwrap();
    assert!(
        validate_mesen_profile_binding(&p, &roots, &exe)
            .unwrap_err()
            .contains("different settings")
    );
}
#[cfg(unix)]
#[test]
fn firmware_symlinks_are_refused() {
    let d = tempdir().unwrap();
    let p = profile(d.path());
    std::fs::create_dir(d.path().join("Firmware")).unwrap();
    let data = d.path().join("bytes");
    std::fs::write(&data, vec![0; 8192]).unwrap();
    std::os::unix::fs::symlink(data, d.path().join("Firmware/disksys.rom")).unwrap();
    assert_eq!(
        inspect_mesen_nes_firmware(&p, &d.path().join("game.fds")).firmware,
        FirmwareReadiness::Unknown
    );
}
#[test]
fn suffixes_do_not_establish_media_support() {
    let d = tempdir().unwrap();
    for name in ["game.fds", "game.nes", "game.unf", "game.zip"] {
        let file = d.path().join(name);
        std::fs::write(&file, b"arbitrary bytes").unwrap();
        assert!(validate_mesen_nes_media(&file).is_err());
    }
}
#[test]
fn syntax_valid_but_uncertified_typed_settings_are_refused() {
    let d = tempdir().unwrap();
    let p = profile(d.path());
    std::fs::write(
        &p.config_path,
        r#"{"Preferences":{"SingleInstance":false},"Nes":42}"#,
    )
    .unwrap();
    let roots = MesenProfileDiscoveryRoots {
        home: d.path().into(),
        xdg_config_home: d.path().into(),
        explicit_configuration_roots: vec![],
        explicit_executables: vec![],
        known_version_outputs: BTreeMap::new(),
    };
    assert!(
        validate_mesen_profile_binding(&p, &roots, &d.path().join("Mesen"))
            .unwrap_err()
            .contains("typed settings schema")
    );
}

#[cfg(unix)]
#[test]
fn broken_firmware_directory_is_unknown_instead_of_proven_missing() {
    let d = tempdir().unwrap();
    let p = profile(d.path());
    std::os::unix::fs::symlink(
        d.path().join("missing-directory"),
        d.path().join("Firmware"),
    )
    .unwrap();
    assert_eq!(
        inspect_mesen_nes_firmware(&p, &d.path().join("game.fds")).firmware,
        FirmwareReadiness::Unknown
    );
}

/// Shaped like a settings.json Mesen 2 saves itself (sections and value
/// types from its typed configuration), trimmed. Synthetic: no real profile.
const REAL_SHAPED_SETTINGS: &str = r#"{
  "Version": "2.1.1",
  "Audio": { "AudioDevice": "", "EnableAudio": true, "MasterVolume": 100 },
  "Input": { "ControllerDeadzoneSize": 2 },
  "Video": { "VideoFilter": "None", "UseBilinearInterpolation": false },
  "Preferences": {
    "Theme": "Light",
    "SingleInstance": false,
    "AutoLoadPatches": true,
    "OverrideGameFolder": false,
    "OverrideSaveDataFolder": true,
    "GameFolder": "",
    "SaveDataFolder": "/home/someone/MesenSaves",
    "ShowFps": false
  },
  "Emulation": { "EmulationSpeed": 100, "RunAheadFrames": 0 },
  "Nes": { "OverwriteOriginalRom": false, "Port1": { "Type": "NesController" } },
  "Snes": {}, "Gameboy": {}, "Gba": {}, "PcEngine": {}, "Sms": {}, "Ws": {}, "Cv": {},
  "Debug": { "Debugger": {} },
  "RecentFiles": { "Items": [] },
  "DefaultKeyMappings": ["Key1", "Key2"],
  "ConfigUpgrade": 3,
  "Netplay": {}, "HdPackBuilder": {},
  "MainWindow": { "WindowLocation": null },
  "SomeFutureSection": [1, 2, 3]
}"#;

fn settings(text: &str) -> std::result::Result<(), String> {
    validate_mesen_settings(&serde_json::from_str(text).unwrap())
}

#[test]
fn a_real_shaped_settings_file_is_accepted_and_unrelated_keys_are_ignored() {
    assert_eq!(settings(REAL_SHAPED_SETTINGS), Ok(()));
    let d = tempdir().unwrap();
    let p = profile(d.path());
    std::fs::write(&p.config_path, REAL_SHAPED_SETTINGS).unwrap();
    let roots = MesenProfileDiscoveryRoots {
        home: d.path().into(),
        xdg_config_home: d.path().join("unused"),
        explicit_configuration_roots: vec![],
        explicit_executables: vec![],
        known_version_outputs: BTreeMap::new(),
    };
    // A portable profile beside the executable.
    assert!(validate_mesen_profile_binding(&p, &roots, &d.path().join("Mesen")).is_ok());
    assert_eq!(mesen_firmware_directory(&p), d.path().join("Firmware"));
}

/// A complete settings.json written by Mesen 2.1.1's own first-run wizard
/// (Mesen aborts on a partial one). Run only when
/// `EMUWIZ_REAL_MESEN_SETTINGS` names such a file; it is read, never written.
#[test]
#[ignore = "needs a wizard-written Mesen settings.json in EMUWIZ_REAL_MESEN_SETTINGS"]
fn a_wizard_written_settings_file_passes_the_contract_once_single_instance_is_off() {
    let Some(path) = std::env::var_os("EMUWIZ_REAL_MESEN_SETTINGS") else {
        return;
    };
    let text = std::fs::read_to_string(path).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap();
    value["Preferences"]["SingleInstance"] = serde_json::Value::Bool(false);
    assert_eq!(validate_mesen_settings(&value), Ok(()));
    value["Preferences"]["SingleInstance"] = serde_json::Value::Bool(true);
    assert!(validate_mesen_settings(&value).is_err());
}

#[test]
fn forwarding_wrong_types_and_firmware_overrides_are_refused() {
    let single =
        REAL_SHAPED_SETTINGS.replace("\"SingleInstance\": false", "\"SingleInstance\": true");
    assert!(settings(&single).unwrap_err().contains("Single instance"));
    let missing = REAL_SHAPED_SETTINGS.replace("\"SingleInstance\": false,", "");
    assert!(settings(&missing).unwrap_err().contains("Single instance"));
    let override_text = REAL_SHAPED_SETTINGS.replace(
        "\"OverrideGameFolder\": false",
        "\"OverrideGameFolder\": \"no\"",
    );
    assert!(
        settings(&override_text)
            .unwrap_err()
            .contains("typed settings schema")
    );
    let folder = REAL_SHAPED_SETTINGS.replace("\"GameFolder\": \"\"", "\"GameFolder\": 7");
    assert!(
        settings(&folder)
            .unwrap_err()
            .contains("typed settings schema")
    );
    let section = REAL_SHAPED_SETTINGS.replace("\"Snes\": {}", "\"Snes\": []");
    assert!(
        settings(&section)
            .unwrap_err()
            .contains("typed settings schema")
    );
    let version = REAL_SHAPED_SETTINGS.replace("\"Version\": \"2.1.1\"", "\"Version\": 2");
    assert!(
        settings(&version)
            .unwrap_err()
            .contains("typed settings schema")
    );
    for firmware in [
        "\"OverrideFirmwareFolder\": true, \"FirmwareFolder\": \"/elsewhere\",",
        "\"FirmwareFolder\": \"/elsewhere\",",
    ] {
        let moved = REAL_SHAPED_SETTINGS.replace("\"Theme\": \"Light\",", firmware);
        assert!(
            settings(&moved).unwrap_err().contains("firmware folder"),
            "{firmware}"
        );
    }
    assert!(settings("{\"Preferences\": 1}").is_err());
    assert!(settings("[]").is_err());
}
