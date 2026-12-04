//! Profile review and selection for the Amiberry ADF route, on private
//! fixtures only. The catalogue-backed click path is tested beside the ADF
//! identity tests (`database/amiga_adf_identity_amiberry_tests.rs`).
use super::*;
use crate::patch_manager::AmigaExecutable;
use std::fs;
use std::os::unix::fs::PermissionsExt;

struct Lab {
    _dir: tempfile::TempDir,
    base: PathBuf,
    exe: PathBuf,
    adf: PathBuf,
    rom: PathBuf,
}

fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    let exe = base.join("bin/amiberry");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let adf = base.join("games/Speedball.adf");
    fs::create_dir_all(adf.parent().unwrap()).unwrap();
    let mut bytes = vec![0u8; 901_120];
    bytes[..4].copy_from_slice(b"DOS\0");
    fs::write(&adf, bytes).unwrap();
    let rom = base.join("kick13.rom");
    fs::write(&rom, b"user-supplied kickstart stand-in").unwrap();
    Lab {
        _dir: dir,
        base,
        exe,
        adf,
        rom,
    }
}

impl Lab {
    fn profile(&self, name: &str, body: &str) -> PathBuf {
        let path = self.base.join("amiberry/configs").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        path
    }
    fn plain(&self) -> String {
        format!(
            "config_description=A500\nchipset_compatible=A500\nkickstart_rom_file={}\njoyport1=joy0\n",
            self.rom.display()
        )
    }
    fn review(&self, profile: &Path) -> Result<ReviewedAmiberryAdfProfile, AmiberryAdfRefusal> {
        review_amiberry_adf_profile(&self.exe, profile, &self.adf, &identity())
    }
    fn installation(&self, configs: Vec<PathBuf>) -> AmigaProfile {
        AmigaProfile {
            profile_id: "Amiberry:test".into(),
            emulator: AmigaEmulatorKind::Amiberry,
            installation_type: AmigaInstallationType::Explicit,
            scope: crate::patch_manager::AmigaProfileScope::User,
            configuration_root: self.base.join("amiberry"),
            global_config_path: None,
            profile_paths: configs,
            executable_candidates: vec![AmigaExecutable {
                path: self.exe.clone(),
                installation_type: AmigaInstallationType::Explicit,
                version: None,
            }],
            eligible: true,
            warnings: Vec::new(),
        }
    }
}

fn identity() -> AmigaAdfLaunchIdentity {
    AmigaAdfLaunchIdentity {
        game_key: "adf-sha1:00".into(),
        source_id: "tosec-amiga".into(),
        source_revision: "2026-10-01".into(),
        catalogue_sha256: "0".repeat(64),
        entry_name: "Speedball (1988)(Image Works)(Disk 1 of 1)".into(),
        matched_algorithm: "SHA-1".into(),
        matched_value: "00".into(),
        standalone: crate::dat::amiga_adf_identity::StandaloneEvidence::TosecSingleMedium,
    }
}

#[test]
fn a_plain_profile_is_reviewed_and_the_scratch_config_names_no_media() {
    let lab = lab();
    let profile = lab.profile("A500.uae", &lab.plain());
    let reviewed = lab.review(&profile).expect("reviewable");
    assert_eq!(reviewed.request.machine_model, "A500");
    assert_eq!(reviewed.request.selected_content, lab.adf);
    assert_eq!(reviewed.request.identity_evidence, "adf-sha1:00");
    assert_eq!(reviewed.machine.floppy_mounts, vec![lab.adf.clone()]);
    assert!(!reviewed.profile_names_disk);
    let seed = reviewed.scratch_config();
    assert!(seed.contains("chipset_compatible=A500\n"));
    assert!(seed.contains(&format!("kickstart_rom_file={}\n", lab.rom.display())));
    assert!(seed.ends_with("floppy0wp=true\n"));
    assert!(!seed.contains(&lab.adf.display().to_string()));
}

#[test]
fn a_profile_naming_this_disk_is_accepted_but_its_media_line_never_reaches_the_seed() {
    let lab = lab();
    let body = format!(
        "{}floppy0={}\nfloppy0wp=false\n",
        lab.plain(),
        lab.adf.display()
    );
    let reviewed = lab.review(&lab.profile("Speedball.uae", &body)).unwrap();
    assert!(reviewed.profile_names_disk);
    assert!(!reviewed.scratch_config().contains("floppy0="));
    assert!(!reviewed.scratch_config().contains("floppy0wp=false"));
    assert!(
        !reviewed
            .scratch_config()
            .contains(&lab.adf.display().to_string())
    );
}

#[test]
fn a_profile_naming_other_media_is_refused() {
    let lab = lab();
    let other = lab.base.join("games/Other.adf");
    fs::write(&other, b"other").unwrap();
    for line in [
        format!("floppy0={}", other.display()),
        format!("floppy1={}", other.display()),
        format!("floppy2={}", lab.adf.display()),
    ] {
        let body = format!("{}{line}\n", lab.plain());
        assert!(
            matches!(
                lab.review(&lab.profile("x.uae", &body)),
                Err(AmiberryAdfRefusal::OtherMedia(_))
            ),
            "{line}"
        );
    }
    for line in [
        "hardfile2=rw,DH0:/games/hd.hdf,32,1,2,512,0,,uae0".to_string(),
        "cdimage0=/games/disc.iso".to_string(),
        "filesystem2=rw,DH0:Work:/home,0".to_string(),
        "config_include=/home/other.uae".to_string(),
        "statefile=/home/state.uss".to_string(),
        "kickstart_ext_rom_file=/roms/ext.rom".to_string(),
    ] {
        let body = format!("{}{line}\n", lab.plain());
        assert!(
            matches!(
                lab.review(&lab.profile("x.uae", &body)),
                Err(AmiberryAdfRefusal::Profile(_))
            ),
            "{line}"
        );
    }
}

#[test]
fn missing_kickstart_and_wrong_machines_are_typed_refusals() {
    let lab = lab();
    let none = lab.profile("none.uae", "chipset_compatible=A500\n");
    assert_eq!(
        lab.review(&none),
        Err(AmiberryAdfRefusal::KickstartNotReady(
            AmigaKickstartState::NotConfigured
        ))
    );
    let missing = lab.profile(
        "missing.uae",
        &format!(
            "chipset_compatible=A500\nkickstart_rom_file={}\n",
            lab.base.join("absent.rom").display()
        ),
    );
    assert_eq!(
        lab.review(&missing),
        Err(AmiberryAdfRefusal::KickstartNotReady(
            AmigaKickstartState::Missing
        ))
    );
    let cd32 = lab.profile(
        "cd32.uae",
        &format!(
            "chipset_compatible=CD32\nkickstart_rom_file={}\n",
            lab.rom.display()
        ),
    );
    assert_eq!(
        lab.review(&cd32),
        Err(AmiberryAdfRefusal::WrongMachine("CD32".into()))
    );
    let implicit = lab.profile(
        "implicit.uae",
        &format!("kickstart_rom_file={}\n", lab.rom.display()),
    );
    assert!(matches!(
        lab.review(&implicit),
        Err(AmiberryAdfRefusal::Profile(_))
    ));
}

#[test]
fn only_adf_media_and_a_safe_executable_are_reviewed() {
    let lab = lab();
    let profile = lab.profile("A500.uae", &lab.plain());
    let dms = lab.base.join("games/Speedball.dms");
    fs::write(&dms, b"dms").unwrap();
    assert_eq!(
        review_amiberry_adf_profile(&lab.exe, &profile, &dms, &identity()),
        Err(AmiberryAdfRefusal::NotAdf)
    );
    fs::set_permissions(&lab.exe, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        lab.review(&profile),
        Err(AmiberryAdfRefusal::Profile(_))
    ));
}

#[test]
fn selection_prefers_the_profile_naming_the_disk_and_never_guesses() {
    let lab = lab();
    let plain = lab.profile("A500.uae", &lab.plain());
    let only = select_amiberry_adf_profile(
        &identity(),
        &lab.adf,
        &lab.installation(vec![plain.clone()]),
    );
    assert_eq!(only.unwrap().request.profile, plain);

    let second = lab.profile("A1200.uae", &lab.plain().replace("A500", "A1200"));
    assert!(matches!(
        select_amiberry_adf_profile(
            &identity(),
            &lab.adf,
            &lab.installation(vec![plain.clone(), second.clone()])
        ),
        Err(AmiberryAdfRefusal::Profile(_))
    ));

    let naming = lab.profile(
        "Speedball.uae",
        &format!("{}floppy0={}\n", lab.plain(), lab.adf.display()),
    );
    let chosen = select_amiberry_adf_profile(
        &identity(),
        &lab.adf,
        &lab.installation(vec![plain, second, naming.clone()]),
    )
    .unwrap();
    assert_eq!(chosen.request.profile, naming);
}

#[test]
fn a_kickstart_step_is_reported_when_no_profile_can_run() {
    let lab = lab();
    let profile = lab.profile("A500.uae", "chipset_compatible=A500\n");
    assert_eq!(
        select_amiberry_adf_profile(&identity(), &lab.adf, &lab.installation(vec![profile])),
        Err(AmiberryAdfRefusal::KickstartNotReady(
            AmigaKickstartState::NotConfigured
        ))
    );
    let mut flatpak = lab.installation(Vec::new());
    flatpak.installation_type = AmigaInstallationType::FlatpakUser;
    assert_eq!(
        select_amiberry_adf_profile(&identity(), &lab.adf, &flatpak),
        Err(AmiberryAdfRefusal::ProfileNotFound)
    );
}
