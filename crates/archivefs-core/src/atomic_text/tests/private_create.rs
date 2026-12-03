//! `create_new_private`: data files appear only complete and owner-only, and a
//! failure never removes the destination pathname.

use super::{Event, fixture, install_hook, stages};
use crate::ArchiveFsError;
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};

fn kind(error: &ArchiveFsError) -> Option<io::ErrorKind> {
    match error {
        ArchiveFsError::Io { source, .. } => Some(source.kind()),
        _ => None,
    }
}

#[test]
fn a_new_private_file_holds_exactly_the_bytes_owner_only_and_leaves_no_stage() {
    let root = fixture();
    let target = root.path().join("card.mcd");
    let bytes: Vec<u8> = (0..=255u8).cycle().take(128 * 1024).collect();
    super::super::create_new_private(&target, &bytes).unwrap();
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(stages(root.path()).is_empty());
}

#[test]
fn any_existing_entry_is_refused_as_existing_and_left_untouched() {
    let root = fixture();
    let file = root.path().join("file");
    fs::write(&file, "theirs").unwrap();
    let dir = root.path().join("dir");
    fs::create_dir(&dir).unwrap();
    let link = root.path().join("link");
    symlink(root.path().join("absent"), &link).unwrap();
    for target in [&file, &dir, &link] {
        let error = super::super::create_new_private(target, b"mine").unwrap_err();
        assert_eq!(
            kind(&error),
            Some(io::ErrorKind::AlreadyExists),
            "{target:?}"
        );
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "theirs");
    assert!(dir.is_dir());
    assert!(
        !root.path().join("absent").exists(),
        "a dangling link is never followed"
    );
    assert!(stages(root.path()).is_empty());
}

#[test]
fn a_failed_write_never_removes_a_destination_someone_else_created() {
    // The replaced writer created the destination first and removed it by
    // path on failure, which could delete a file another writer had put
    // there. Now the destination name does not exist until publication.
    let root = fixture();
    let target = root.path().join("export.mcs");
    let other = target.clone();
    let _reset = install_hook(move |event, _| {
        if event == Event::BeforeSync {
            fs::write(&other, "another writer's file").unwrap();
            return Err(io::Error::other("injected write failure"));
        }
        Ok(())
    });
    assert!(super::super::create_new_private(&target, b"ours").is_err());
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        "another writer's file"
    );
    assert!(
        stages(root.path()).is_empty(),
        "only our own stage is removed"
    );
}

#[test]
fn a_destination_that_appears_before_publication_is_kept_and_reported_existing() {
    let root = fixture();
    let target = root.path().join("backup.bin");
    let other = target.clone();
    let _reset = install_hook(move |event, _| {
        if event == Event::BeforeRename {
            fs::write(&other, "raced in").unwrap();
        }
        Ok(())
    });
    let error = super::super::create_new_private(&target, b"ours").unwrap_err();
    assert_eq!(kind(&error), Some(io::ErrorKind::AlreadyExists));
    assert_eq!(fs::read_to_string(&target).unwrap(), "raced in");
    assert!(stages(root.path()).is_empty());
}

#[test]
fn a_missing_folder_is_refused_and_not_created() {
    let root = fixture();
    let target = root.path().join("missing").join("card.mcd");
    assert!(super::super::create_new_private(&target, b"x").is_err());
    assert!(!root.path().join("missing").exists());
}

#[test]
fn a_destination_made_by_another_writer_never_widens_the_private_mode() {
    // Another writer creates a world-readable destination after staging
    // began. The filled stage stays 0600; if that file then disappears, what
    // is published is still 0600.
    let root = fixture();
    let target = root.path().join("card.mcd");
    let other = target.clone();
    let stage_modes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = stage_modes.clone();
    let _reset = install_hook(move |event, stage| {
        match event {
            Event::Created => {
                fs::write(&other, "someone else's").unwrap();
                fs::set_permissions(&other, fs::Permissions::from_mode(0o644)).unwrap();
            }
            Event::BeforeSync | Event::BeforePublish => {
                seen.borrow_mut()
                    .push(fs::metadata(stage).unwrap().permissions().mode() & 0o777);
            }
            Event::BeforeRename => fs::remove_file(&other).unwrap(),
            _ => {}
        }
        Ok(())
    });
    super::super::create_new_private(&target, b"private bytes").unwrap();
    assert_eq!(*stage_modes.borrow(), vec![0o600, 0o600]);
    assert_eq!(fs::read(&target).unwrap(), b"private bytes");
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(stages(root.path()).is_empty());
}
