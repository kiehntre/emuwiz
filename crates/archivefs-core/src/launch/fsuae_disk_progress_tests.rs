use super::*;

const KEY: &str = "unverified:game:1111222233334444";
const DISK: &str = "Disk 1.sdf";

fn build(version: &str) -> FsUaeBuild {
    FsUaeBuild {
        version: Some(version.into()),
        build_sha256: "abcdef0123456789ffff".into(),
    }
}

/// An overlay as FS-UAE writes it: its format header, then the game's writes.
fn overlay(progress: &str) -> Vec<u8> {
    let mut bytes = b"UAE-1ADF".to_vec();
    bytes.extend_from_slice(progress.as_bytes());
    bytes
}

struct Lab {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            root: dir.path().to_path_buf(),
            _dir: dir,
        }
    }
    fn folder(&self, version: &str) -> PathBuf {
        states_folder(&self.root, &build(version), KEY)
    }
    /// FS-UAE `version` ran and the game wrote `progress` to its disk.
    fn play(&self, version: &str, progress: &str) {
        let folder = self.folder(version);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(DISK), overlay(progress)).unwrap();
    }
    fn on_disk(&self, version: &str) -> Vec<u8> {
        std::fs::read(self.folder(version).join(DISK)).unwrap()
    }
    fn launch(&self, version: &str) -> Result<(), String> {
        prepare_for_launch(&self.root, &build(version), KEY)
    }
    fn kept(&self) -> usize {
        std::fs::read_dir(progress_folder(&self.root, KEY).join(KEPT)).map_or(0, |e| e.count())
    }
}

/// Progress follows the game to a newer FS-UAE and back to an older one.
#[test]
fn disk_progress_follows_the_game_up_and_down_versions() {
    let lab = Lab::new();
    lab.launch("3.1.66").unwrap();
    lab.play("3.1.66", "level 2");
    save_after_exit(&lab.root, KEY).unwrap();

    lab.launch("3.2.0").unwrap();
    assert_eq!(lab.on_disk("3.2.0"), overlay("level 2"), "an update");
    lab.play("3.2.0", "level 5");
    save_after_exit(&lab.root, KEY).unwrap();

    lab.launch("3.1.66").unwrap();
    assert_eq!(lab.on_disk("3.1.66"), overlay("level 5"), "a downgrade");
    assert!(lab.kept() >= 1, "the older copy it replaced is kept");
    assert!(conflicts(&lab.root, KEY).is_empty());
}

/// Progress left in a version's folder by a crash is taken in at the next
/// launch, whichever version that is.
#[test]
fn progress_left_by_an_unexpected_shutdown_is_not_lost() {
    let lab = Lab::new();
    lab.launch("3.1.66").unwrap();
    lab.play("3.1.66", "level 3");
    // No save after exit: EmuWiz or the computer stopped.
    lab.launch("3.2.0").unwrap();
    assert_eq!(lab.on_disk("3.2.0"), overlay("level 3"));
}

/// Two versions that both made progress since they last agreed: nothing is
/// overwritten, Play waits, and the person's choice is then given to both.
#[test]
fn progress_changed_in_two_places_waits_for_a_choice() {
    let lab = Lab::new();
    lab.play("3.1.66", "level 2");
    lab.launch("3.2.0").unwrap();
    lab.play("3.2.0", "level 4 (new)");
    lab.play("3.1.66", "level 3 (old)");
    let error = lab.launch("3.2.0").unwrap_err();
    assert!(error.contains("Choose"), "{error}");
    assert_eq!(lab.on_disk("3.2.0"), overlay("level 4 (new)"), "untouched");
    assert_eq!(lab.on_disk("3.1.66"), overlay("level 3 (old)"), "untouched");
    let found = conflicts(&lab.root, KEY);
    assert_eq!(found.len(), 1);
    let sources: Vec<&str> = found[0]
        .candidates
        .iter()
        .map(|c| c.source.as_str())
        .collect();
    assert_eq!(sources, [EMUWIZ_COPY, "3.1.66", "3.2.0"]);
    // Still waiting: another launch changes nothing.
    assert!(lab.launch("3.1.66").is_err());

    let newer = &found[0].candidates[2];
    choose(&lab.root, KEY, DISK, &newer.sha256).unwrap();
    lab.launch("3.1.66").unwrap();
    assert_eq!(lab.on_disk("3.1.66"), overlay("level 4 (new)"));
    lab.launch("3.2.0").unwrap();
    assert_eq!(lab.on_disk("3.2.0"), overlay("level 4 (new)"));
    // The copy not chosen is kept.
    let old = &found[0].candidates[1];
    assert_eq!(
        std::fs::read(kept_path(
            &progress_folder(&lab.root, KEY),
            DISK,
            &old.sha256
        ))
        .unwrap(),
        overlay("level 3 (old)")
    );
    assert!(
        choose(&lab.root, KEY, DISK, &old.sha256).is_err(),
        "answered"
    );
}

/// A copy in a form EmuWiz cannot compare is never merged: it is offered.
#[test]
fn an_overlay_in_another_format_is_not_merged() {
    let lab = Lab::new();
    lab.play("3.1.66", "level 2");
    lab.launch("3.1.66").unwrap();
    let folder = lab.folder("3.2.0");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(DISK), b"FUTURE-FORMAT progress").unwrap();
    assert!(lab.launch("3.1.66").is_err());
    assert_eq!(lab.on_disk("3.1.66"), overlay("level 2"));
}

/// Save states stay with their version; only disk progress moves.
#[test]
fn save_states_are_never_shared_between_versions() {
    let lab = Lab::new();
    lab.play("3.1.66", "level 2");
    std::fs::write(lab.folder("3.1.66").join("Saved State 1.uss"), b"state").unwrap();
    lab.launch("3.2.0").unwrap();
    assert!(!lab.folder("3.2.0").join("Saved State 1.uss").exists());
    assert_eq!(lab.on_disk("3.2.0"), overlay("level 2"));
}

#[test]
fn an_overlay_reached_through_a_link_is_ignored() {
    let lab = Lab::new();
    let folder = lab.folder("3.1.66");
    std::fs::create_dir_all(&folder).unwrap();
    let outside = lab.root.join("outside.sdf");
    std::fs::write(&outside, overlay("not ours")).unwrap();
    std::os::unix::fs::symlink(&outside, folder.join(DISK)).unwrap();
    lab.launch("3.2.0").unwrap();
    assert!(!lab.folder("3.2.0").join(DISK).exists());
    assert_eq!(kept_disks(&lab.root, KEY), 0);
}

/// Another game's progress is never taken.
#[test]
fn games_never_share_progress() {
    let lab = Lab::new();
    lab.play("3.1.66", "level 2");
    let other = "unverified:other:5555666677778888";
    prepare_for_launch(&lab.root, &build("3.2.0"), other).unwrap();
    assert!(
        !states_folder(&lab.root, &build("3.2.0"), other)
            .join(DISK)
            .exists()
    );
}

/// Codex review on #714: a kept copy that no longer holds what its name says
/// (truncated, modified, a link or a folder) is not a backup. The replacement
/// that needed it is refused and every copy stays as it was.
#[test]
fn a_damaged_kept_copy_is_never_counted_as_a_backup() {
    for damage in ["truncated", "modified", "symlink", "directory"] {
        let lab = Lab::new();
        lab.launch("3.1.66").unwrap();
        lab.play("3.1.66", "level 2");
        save_after_exit(&lab.root, KEY).unwrap();
        lab.play("3.1.66", "level 3");
        // Taking "level 3" in keeps the canonical "level 2" first.
        let folder = progress_folder(&lab.root, KEY);
        let canonical = std::fs::read(folder.join(DISK)).unwrap();
        let sha = hex(&Sha256::digest(&canonical));
        let kept = kept_path(&folder, DISK, &sha);
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        match damage {
            "truncated" => std::fs::write(&kept, &canonical[..4]).unwrap(),
            "modified" => std::fs::write(&kept, overlay("level 9")).unwrap(),
            "symlink" => {
                let elsewhere = lab.root.join("elsewhere.sdf");
                std::fs::write(&elsewhere, &canonical).unwrap();
                std::os::unix::fs::symlink(&elsewhere, &kept).unwrap();
            }
            _ => std::fs::create_dir(&kept).unwrap(),
        }
        let error = save_after_exit(&lab.root, KEY).unwrap_err();
        assert!(error.contains("failed its check"), "{damage}: {error}");
        assert!(
            error.contains(&kept.display().to_string()),
            "{damage}: names the file"
        );
        assert_eq!(
            std::fs::read(folder.join(DISK)).unwrap(),
            canonical,
            "{damage}: the canonical copy is not replaced"
        );
        assert_eq!(lab.on_disk("3.1.66"), overlay("level 3"), "{damage}");
        let after = std::fs::symlink_metadata(&kept).unwrap();
        match damage {
            "symlink" => assert!(after.file_type().is_symlink()),
            "directory" => assert!(after.is_dir()),
            _ => assert_ne!(std::fs::read(&kept).unwrap(), canonical),
        }
    }
}

/// A conflict is offered only with copies whose backups verify.
#[test]
fn a_conflict_is_never_offered_with_a_damaged_kept_copy() {
    let lab = Lab::new();
    lab.launch("3.1.66").unwrap();
    lab.play("3.1.66", "level 2");
    save_after_exit(&lab.root, KEY).unwrap();
    lab.launch("3.2.0").unwrap();
    lab.play("3.1.66", "level 4 on the old one");
    lab.play("3.2.0", "level 5 on the new one");
    let folder = progress_folder(&lab.root, KEY);
    let old = overlay("level 4 on the old one");
    let kept = kept_path(&folder, DISK, &hex(&Sha256::digest(&old)));
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    std::fs::write(&kept, b"UAE-1ADF").unwrap();
    assert!(lab.launch("3.2.0").is_err());
    assert!(conflicts(&lab.root, KEY).is_empty(), "nothing is offered");
    assert_eq!(lab.on_disk("3.1.66"), old);
    assert_eq!(lab.on_disk("3.2.0"), overlay("level 5 on the new one"));
}

/// A damaged backup blocks only until the person sets it aside: it is moved,
/// as it is, into `kept/damaged/`, a fresh backup is made and verified, and
/// the progress continues. Nothing is deleted.
#[test]
fn a_damaged_backup_set_aside_lets_the_game_continue() {
    for damage in ["modified", "symlink", "directory"] {
        let lab = Lab::new();
        lab.launch("3.1.66").unwrap();
        lab.play("3.1.66", "level 2");
        save_after_exit(&lab.root, KEY).unwrap();
        lab.play("3.1.66", "level 3");
        let folder = progress_folder(&lab.root, KEY);
        let canonical = std::fs::read(folder.join(DISK)).unwrap();
        let sha = hex(&Sha256::digest(&canonical));
        let kept = kept_path(&folder, DISK, &sha);
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        match damage {
            "modified" => std::fs::write(&kept, overlay("level 9")).unwrap(),
            "symlink" => std::os::unix::fs::symlink(lab.root.join("gone"), &kept).unwrap(),
            _ => std::fs::create_dir(&kept).unwrap(),
        }
        assert!(lab.launch("3.1.66").is_err(), "{damage}");
        let damaged = damaged_backups(&lab.root, KEY);
        assert_eq!(damaged.len(), 1, "{damage}");
        assert_eq!(damaged[0].path, kept);

        let aside = set_aside_damaged_backup(&lab.root, KEY, &damaged[0].name).unwrap();
        assert!(aside.starts_with(folder.join(KEPT).join(DAMAGED)));
        let moved = std::fs::symlink_metadata(&aside).unwrap();
        match damage {
            "modified" => assert_eq!(std::fs::read(&aside).unwrap(), overlay("level 9")),
            "symlink" => assert!(moved.file_type().is_symlink()),
            _ => assert!(moved.is_dir()),
        }
        assert_eq!(
            std::fs::read(&kept).unwrap(),
            canonical,
            "{damage}: fresh backup"
        );
        assert!(damaged_backups(&lab.root, KEY).is_empty(), "{damage}");
        assert_eq!(
            std::fs::read(folder.join(DISK)).unwrap(),
            overlay("level 3"),
            "{damage}: the newer progress continues"
        );
        lab.launch("3.2.0").unwrap();
        assert_eq!(lab.on_disk("3.2.0"), overlay("level 3"), "{damage}");
    }
}

/// Only a backup that really fails its check can be set aside.
#[test]
fn a_good_backup_is_never_set_aside() {
    let lab = Lab::new();
    lab.launch("3.1.66").unwrap();
    lab.play("3.1.66", "level 2");
    save_after_exit(&lab.root, KEY).unwrap();
    lab.play("3.1.66", "level 3");
    save_after_exit(&lab.root, KEY).unwrap();
    let kept = std::fs::read_dir(progress_folder(&lab.root, KEY).join(KEPT))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let name = kept.file_name().into_string().unwrap();
    assert!(damaged_backups(&lab.root, KEY).is_empty());
    assert!(set_aside_damaged_backup(&lab.root, KEY, &name).is_err());
    assert!(kept.path().is_file(), "left where it was");
}

/// Codex review on #714 (batch #721): EmuWiz stopped after writing the
/// canonical copy but before saving `sync.json`. The next launch adopts the
/// copy it wrote instead of handing an older version its old progress.
#[test]
fn a_take_in_interrupted_before_its_record_is_saved_is_finished_next_launch() {
    let lab = Lab::new();
    lab.launch("3.1.66").unwrap();
    lab.play("3.1.66", "level 2");
    save_after_exit(&lab.root, KEY).unwrap();
    lab.launch("3.2.0").unwrap();
    lab.play("3.2.0", "level 5");
    let record = progress_folder(&lab.root, KEY).join(RECORD);
    let before = std::fs::read(&record).unwrap();
    save_after_exit(&lab.root, KEY).unwrap();
    // The interruption: the canonical copy is written, sync.json is not.
    std::fs::write(&record, &before).unwrap();
    assert_eq!(
        std::fs::read(progress_folder(&lab.root, KEY).join(DISK)).unwrap(),
        overlay("level 5")
    );

    lab.launch("3.1.66").unwrap();
    assert_eq!(
        lab.on_disk("3.1.66"),
        overlay("level 5"),
        "not the older progress"
    );
    lab.launch("3.2.0").unwrap();
    assert_eq!(lab.on_disk("3.2.0"), overlay("level 5"));
    assert!(conflicts(&lab.root, KEY).is_empty());
}

/// A canonical copy that differs from its record with no interrupted save to
/// explain it is never used or overwritten silently, and never locks the game
/// out: every copy is kept and offered as a choice. Until the person chooses,
/// launches wait and nothing changes.
#[test]
fn a_canonical_copy_changed_outside_emuwiz_is_offered_as_a_choice() {
    for pick_edited in [false, true] {
        let lab = Lab::new();
        lab.launch("3.1.66").unwrap();
        lab.play("3.1.66", "level 2");
        save_after_exit(&lab.root, KEY).unwrap();
        let canonical = progress_folder(&lab.root, KEY).join(DISK);
        std::fs::write(&canonical, overlay("edited elsewhere")).unwrap();

        // Not sure: nothing is chosen, every launch waits, nothing changes.
        for _ in 0..2 {
            let error = lab.launch("3.1.66").unwrap_err();
            assert!(error.contains("Choose which to continue with"), "{error}");
            assert_eq!(lab.on_disk("3.1.66"), overlay("level 2"));
            assert_eq!(
                std::fs::read(&canonical).unwrap(),
                overlay("edited elsewhere")
            );
        }
        let offered = conflicts(&lab.root, KEY);
        assert_eq!(offered.len(), 1);
        let sources: Vec<&str> = offered[0]
            .candidates
            .iter()
            .map(|c| c.source.as_str())
            .collect();
        assert_eq!(sources, vec![EMUWIZ_COPY, "3.1.66"]);

        let pick = &offered[0].candidates[usize::from(!pick_edited)];
        choose(&lab.root, KEY, DISK, &pick.sha256).unwrap();
        lab.launch("3.1.66").unwrap();
        let expected = if pick_edited {
            overlay("edited elsewhere")
        } else {
            overlay("level 2")
        };
        assert_eq!(lab.on_disk("3.1.66"), expected);
        lab.launch("3.2.0").unwrap();
        assert_eq!(lab.on_disk("3.2.0"), expected);
        // Both copies stay kept and verified.
        for candidate in &offered[0].candidates {
            let kept = kept_path(&progress_folder(&lab.root, KEY), DISK, &candidate.sha256);
            assert!(kept_copy_verifies(&kept, &candidate.sha256));
        }
    }
}

/// EmuWiz stopped between its two writes, then the newer version was played
/// on before the next launch: not provable, so every copy is offered.
#[test]
fn progress_made_after_an_interrupted_save_is_offered_not_lost() {
    let lab = Lab::new();
    lab.launch("3.1.66").unwrap();
    lab.play("3.1.66", "level 2");
    save_after_exit(&lab.root, KEY).unwrap();
    lab.launch("3.2.0").unwrap();
    lab.play("3.2.0", "level 5");
    let record = progress_folder(&lab.root, KEY).join(RECORD);
    let before = std::fs::read(&record).unwrap();
    save_after_exit(&lab.root, KEY).unwrap();
    std::fs::write(&record, &before).unwrap();
    lab.play("3.2.0", "level 6");

    assert!(lab.launch("3.1.66").is_err());
    let offered = conflicts(&lab.root, KEY);
    let shas: BTreeSet<String> = offered[0]
        .candidates
        .iter()
        .map(|c| c.sha256.clone())
        .collect();
    for progress in ["level 2", "level 5", "level 6"] {
        assert!(
            shas.contains(&hex(&Sha256::digest(overlay(progress)))),
            "{progress} is offered"
        );
    }
    let newest = hex(&Sha256::digest(overlay("level 6")));
    choose(&lab.root, KEY, DISK, &newest).unwrap();
    lab.launch("3.1.66").unwrap();
    assert_eq!(lab.on_disk("3.1.66"), overlay("level 6"));
}

/// Codex review on #724: an existing canonical copy that cannot be read
/// (here too large, or a folder) was treated like a missing one and replaced
/// without a backup. It is never replaced; it can be set aside, after which
/// the progress continues through the usual choice.
#[test]
fn an_unreadable_canonical_copy_is_never_replaced_without_a_backup() {
    for damage in ["oversized", "directory"] {
        let lab = Lab::new();
        lab.launch("3.1.66").unwrap();
        lab.play("3.1.66", "level 2");
        save_after_exit(&lab.root, KEY).unwrap();
        let canonical = progress_folder(&lab.root, KEY).join(DISK);
        std::fs::remove_file(&canonical).unwrap();
        if damage == "oversized" {
            let mut big = overlay("level 2");
            big.resize(MAX_OVERLAY_BYTES as usize + 1, 0);
            std::fs::write(&canonical, &big).unwrap();
        } else {
            std::fs::create_dir(&canonical).unwrap();
        }
        lab.play("3.1.66", "level 3");

        let error = save_after_exit(&lab.root, KEY).unwrap_err();
        assert!(error.contains("cannot be read"), "{damage}: {error}");
        assert!(lab.launch("3.2.0").is_err(), "{damage}");
        let meta = std::fs::symlink_metadata(&canonical).unwrap();
        if damage == "oversized" {
            assert_eq!(meta.len(), MAX_OVERLAY_BYTES + 1, "not replaced");
        } else {
            assert!(meta.is_dir(), "not replaced");
        }

        let damaged = damaged_backups(&lab.root, KEY);
        assert_eq!(damaged.len(), 1, "{damage}");
        assert_eq!(damaged[0].path, canonical);
        let aside = set_aside_damaged_backup(&lab.root, KEY, &damaged[0].name).unwrap();
        assert!(
            std::fs::symlink_metadata(&aside).is_ok(),
            "{damage}: kept aside"
        );
        // With EmuWiz's copy gone, the version's progress is offered.
        let offered = conflicts(&lab.root, KEY);
        let level3 = hex(&Sha256::digest(overlay("level 3")));
        assert!(offered[0].candidates.iter().any(|c| c.sha256 == level3));
        choose(&lab.root, KEY, DISK, &level3).unwrap();
        lab.launch("3.2.0").unwrap();
        assert_eq!(lab.on_disk("3.2.0"), overlay("level 3"), "{damage}");
    }
}
