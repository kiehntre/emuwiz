use super::*;

/// A minimal 64-bit little-endian ELF shared-object header for this machine.
fn library() -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[16..18].copy_from_slice(&3u16.to_le_bytes());
    let machine: u16 = if cfg!(target_arch = "aarch64") {
        183
    } else {
        62
    };
    bytes[18..20].copy_from_slice(&machine.to_le_bytes());
    bytes
}

struct Lab {
    _dir: tempfile::TempDir,
    system: PathBuf,
    plugins: PathBuf,
    receipts: PathBuf,
}

fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let system = dir.path().join("retroarch/system");
    fs::create_dir_all(&system).unwrap();
    fs::write(system.join("capsimg.so"), library()).unwrap();
    let base = dir.path().join("Documents/FS-UAE");
    fs::create_dir_all(&base).unwrap();
    Lab {
        plugins: base.join("Plugins"),
        receipts: dir.path().join("data").join(RECEIPTS_FOLDER),
        system,
        _dir: dir,
    }
}

#[test]
fn the_fsuae_plugin_is_installed_from_retroarchs_copy_and_undone() {
    let lab = lab();
    if crate::launch::amiga_caps_plugin::fsuae_caps_plugin_files(&lab.plugins).is_none() {
        return; // no FS-UAE plugin build for this machine
    }
    assert!(crate::launch::amiga_caps_plugin::require_fsuae_caps_plugin(&lab.plugins).is_err());
    let plan = plan_fsuae_caps_plugin(&lab.plugins, std::slice::from_ref(&lab.system)).unwrap();
    assert_eq!(plan.files.len(), 2);
    assert!(plan.describe()[0].contains("capsimg.so"));
    let receipt = apply(&plan, &lab.receipts).unwrap();
    assert!(crate::launch::amiga_caps_plugin::require_fsuae_caps_plugin(&lab.plugins).is_ok());
    assert_eq!(
        find_receipt(&lab.receipts, FSUAE_CAPSIMG, &lab.plugins),
        Some(receipt.clone())
    );
    // The source is untouched.
    assert_eq!(fs::read(lab.system.join("capsimg.so")).unwrap(), library());

    let report = undo(&receipt, &lab.receipts);
    assert!(report.kept.is_empty(), "{report:?}");
    assert!(!lab.plugins.exists(), "the folders it created are gone");
    assert!(
        lab.plugins.parent().unwrap().exists(),
        "FS-UAE's own folder stays"
    );
    assert_eq!(
        find_receipt(&lab.receipts, FSUAE_CAPSIMG, &lab.plugins),
        None
    );
}

#[test]
fn existing_files_are_never_replaced_and_only_missing_ones_are_planned() {
    let lab = lab();
    let Some((ini, library_path)) =
        crate::launch::amiga_caps_plugin::fsuae_caps_plugin_files(&lab.plugins)
    else {
        return;
    };
    fs::create_dir_all(ini.parent().unwrap()).unwrap();
    fs::write(&ini, "[plugin]\nname = CAPSImg\nversion = 4.2\n").unwrap();
    let plan = plan_fsuae_caps_plugin(&lab.plugins, std::slice::from_ref(&lab.system)).unwrap();
    assert_eq!(plan.files.len(), 1);
    assert_eq!(plan.files[0].target, library_path);
    // Something appears at the target after planning: refused, unchanged.
    fs::create_dir_all(library_path.parent().unwrap()).unwrap();
    fs::write(&library_path, b"the person's own").unwrap();
    assert!(
        apply(&plan, &lab.receipts)
            .unwrap_err()
            .contains("already exists")
    );
    assert_eq!(fs::read(&library_path).unwrap(), b"the person's own");
    assert_eq!(
        fs::read_to_string(&ini).unwrap(),
        "[plugin]\nname = CAPSImg\nversion = 4.2\n"
    );
}

#[test]
fn a_changed_source_or_missing_library_is_refused() {
    let lab = lab();
    if crate::launch::amiga_caps_plugin::fsuae_caps_plugin_files(&lab.plugins).is_none() {
        return;
    }
    let plan = plan_fsuae_caps_plugin(&lab.plugins, std::slice::from_ref(&lab.system)).unwrap();
    let mut changed = library();
    changed.push(0);
    fs::write(lab.system.join("capsimg.so"), changed).unwrap();
    assert!(apply(&plan, &lab.receipts).unwrap_err().contains("changed"));
    assert!(!lab.plugins.exists(), "nothing was created");

    fs::write(lab.system.join("capsimg.so"), b"not a library").unwrap();
    assert!(plan_fsuae_caps_plugin(&lab.plugins, std::slice::from_ref(&lab.system)).is_err());
}

#[test]
fn undo_keeps_a_file_changed_since_the_install() {
    let lab = lab();
    let Some((ini, _)) = crate::launch::amiga_caps_plugin::fsuae_caps_plugin_files(&lab.plugins)
    else {
        return;
    };
    let plan = plan_fsuae_caps_plugin(&lab.plugins, std::slice::from_ref(&lab.system)).unwrap();
    let receipt = apply(&plan, &lab.receipts).unwrap();
    fs::write(&ini, "[plugin]\nname = CAPSImg\nversion = 5.1\n# edited\n").unwrap();
    let report = undo(&receipt, &lab.receipts);
    assert_eq!(report.kept.first(), Some(&ini));
    assert!(ini.exists(), "an edited file is the person's now");
    assert!(
        find_receipt(&lab.receipts, FSUAE_CAPSIMG, &lab.plugins).is_some(),
        "the receipt stays while its files remain"
    );
}

#[test]
fn a_plan_cannot_write_outside_its_folder() {
    let lab = lab();
    let plan = ComponentInstallPlan {
        component: "x".into(),
        title: "x".into(),
        root: lab.plugins.clone(),
        files: vec![PlannedFile {
            target: lab.plugins.join("../escape.txt"),
            source: PlannedSource::Text("x".into()),
        }],
    };
    assert!(apply(&plan, &lab.receipts).is_err());
    assert!(!lab.plugins.parent().unwrap().join("escape.txt").exists());
}

/// Codex review on #724: O_NOFOLLOW guards only the last component. If the
/// plugin's folder is swapped for a link to another installation holding the
/// same bytes, Undo must not delete that installation's file.
#[test]
fn undo_never_removes_a_file_through_a_swapped_folder() {
    let lab = lab();
    let Some((ini, library_path)) =
        crate::launch::amiga_caps_plugin::fsuae_caps_plugin_files(&lab.plugins)
    else {
        return;
    };
    let plan = plan_fsuae_caps_plugin(&lab.plugins, std::slice::from_ref(&lab.system)).unwrap();
    let receipt = apply(&plan, &lab.receipts).unwrap();
    // Another installation with identical files, then the folder swap.
    let other = lab.plugins.parent().unwrap().join("OtherInstall");
    fs::rename(&lab.plugins, &other).unwrap();
    std::os::unix::fs::symlink(&other, &lab.plugins).unwrap();
    let other_ini = other.join(ini.strip_prefix(&lab.plugins).unwrap());
    let other_library = other.join(library_path.strip_prefix(&lab.plugins).unwrap());
    assert!(other_ini.is_file() && other_library.is_file());

    let report = undo(&receipt, &lab.receipts);
    assert!(
        report
            .removed
            .iter()
            .all(|p| p != &ini && p != &library_path)
    );
    assert!(
        other_ini.is_file(),
        "the other installation keeps its files"
    );
    assert!(other_library.is_file());
    assert!(
        find_receipt(&lab.receipts, FSUAE_CAPSIMG, &lab.plugins).is_some(),
        "the receipt stays while its files remain"
    );
}
