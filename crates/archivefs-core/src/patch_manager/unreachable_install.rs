//! An interrupted install whose folder is gone (#390).
//!
//! Startup recovery cannot settle such a record, because nothing proves what
//! happened to the files, so it keeps it and reports it at every start. Here a
//! person can look at what it recorded and set it aside: the record is moved,
//! whole, to a folder beside the others, never deleted, and can be put back.
//! Backups, installed files and the install folder are not touched.
use super::shared_transaction::{
    SHARED_MAX_JOURNAL_BYTES, read_pending_journal, rename_no_replace, root_is_unreachable,
};
use super::{SharedRecoveryState, discover_pending_operations};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

const SET_ASIDE: &str = "set-aside";
const PENDING: &str = ".pending.json";
/// A record younger than this may belong to an install that is starting now
/// and has not made its folder yet.
const SETTLED_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// What an interrupted install recorded, as reviewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreachableInstall {
    pub operation_id: String,
    pub record: PathBuf,
    pub install_folder: PathBuf,
    pub files: Vec<UnreachableInstallFile>,
    /// The record's exact bytes at review.
    digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreachableInstallFile {
    pub destination: PathBuf,
    /// EmuWiz's copy of the file that was there before, if it made one.
    pub backup: Option<PathBuf>,
    pub backup_present: bool,
}

/// Of the exact bytes, read only up to the size a record may have.
fn digest(path: &Path) -> Result<String, String> {
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let unfit = || format!("{} is not a record's size or kind", path.display());
    let metadata = std::fs::symlink_metadata(path).map_err(failed)?;
    if !metadata.is_file() || metadata.len() > SHARED_MAX_JOURNAL_BYTES {
        return Err(unfit());
    }
    // It may have grown since it was looked at.
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(SHARED_MAX_JOURNAL_BYTES + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(failed)?;
    if bytes.len() as u64 > SHARED_MAX_JOURNAL_BYTES {
        return Err(unfit());
    }
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Reads what `record` says. Only a pending record directly in `history_root`
/// is accepted, and nothing is changed.
pub fn review_unreachable_install(
    history_root: &Path,
    record: &Path,
) -> Result<UnreachableInstall, String> {
    let named = record
        .file_name()
        .is_some_and(|name| name.to_string_lossy().ends_with(PENDING));
    if record.parent() != Some(history_root) || !named {
        return Err(format!(
            "{} is not an interrupted install's record",
            record.display()
        ));
    }
    let before = digest(record)?;
    let journal = read_pending_journal(record).map_err(|e| e.detail)?;
    if digest(record)? != before {
        return Err("the record changed while it was read".into());
    }
    if journal.operation_type != "shared_mod_apply"
        || !matches!(
            journal.transaction_state,
            SharedRecoveryState::Planned
                | SharedRecoveryState::Applying
                | SharedRecoveryState::ApplyFailed
        )
    {
        return Err("the record is not of an interrupted install".into());
    }
    let path = |p: &super::SharedTransactionPath| {
        p.to_path_buf()
            .map_err(|_| "a path in the record cannot be read".to_string())
    };
    let mut files = Vec::new();
    for entry in &journal.entries {
        let backup = entry.backup_path.as_ref().map(path).transpose()?;
        files.push(UnreachableInstallFile {
            destination: path(&entry.plan_entry.destination_root)?
                .join(path(&entry.plan_entry.destination_relative_path)?),
            backup_present: backup
                .as_ref()
                .is_some_and(|b| std::fs::symlink_metadata(b).is_ok_and(|m| m.is_file())),
            backup,
        });
    }
    Ok(UnreachableInstall {
        operation_id: journal.operation_id,
        record: record.to_path_buf(),
        install_folder: path(&journal.destination_root)?,
        files,
        digest: before,
    })
}

/// Sets the reviewed record aside, so it is no longer reported. Refused when
/// the record changed since the review, or when the install folder can be
/// opened again: the ordinary check settles it then.
pub fn set_aside_unreachable_install(
    history_root: &Path,
    reviewed: &UnreachableInstall,
) -> Result<PathBuf, String> {
    if review_unreachable_install(history_root, &reviewed.record)?.digest != reviewed.digest {
        return Err("the record changed since you reviewed it. Review it again.".into());
    }
    if !root_is_unreachable(&reviewed.install_folder) {
        return Err(format!(
            "{} can be opened again, so EmuWiz can check this install. Nothing was changed.",
            reviewed.install_folder.display()
        ));
    }
    let recent = std::fs::symlink_metadata(&reviewed.record)
        .and_then(|m| m.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < SETTLED_AFTER));
    if recent {
        return Err("the install was recorded moments ago and may still be running. Try again in a minute; nothing was changed.".into());
    }
    let folder = history_root.join(SET_ASIDE);
    match std::fs::create_dir(&folder) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("{}: {e}", folder.display())),
    }
    let name = reviewed.record.file_name().ok_or("no record name")?;
    let name = name.to_string_lossy();
    let stem = name.strip_suffix(PENDING).ok_or("no record name")?;
    // An earlier record of the same name is kept beside this one.
    let target = (1..100)
        .map(|n| match n {
            1 => folder.join(&*name),
            n => folder.join(format!("{stem}.{n}{PENDING}")),
        })
        .find(|path| std::fs::symlink_metadata(path).is_err())
        .ok_or("too many records of this name are set aside")?;
    move_record(&reviewed.record, &target)?;
    Ok(target)
}

/// Records set aside earlier, in name order.
pub fn set_aside_installs(history_root: &Path) -> Vec<PathBuf> {
    let folder = history_root.join(SET_ASIDE);
    if !is_plain_folder(&folder) {
        return Vec::new();
    }
    let mut records: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(PENDING))
                && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        })
        .collect();
    records.sort();
    records
}

/// A record set aside earlier, and where it stands now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAsideInstall {
    pub record: PathBuf,
    /// `None` when the record can no longer be read.
    pub install_folder: Option<PathBuf>,
    /// The folder can be opened again, so the install could be checked.
    pub folder_is_back: bool,
}

/// [`set_aside_installs`], each with the state of its install folder.
/// Read-only.
pub fn review_set_aside_installs(history_root: &Path) -> Vec<SetAsideInstall> {
    set_aside_installs(history_root)
        .into_iter()
        .map(|record| {
            let install_folder = record
                .parent()
                .and_then(|folder| review_unreachable_install(folder, &record).ok())
                .map(|install| install.install_folder);
            SetAsideInstall {
                folder_is_back: install_folder
                    .as_ref()
                    .is_some_and(|folder| !root_is_unreachable(folder)),
                install_folder,
                record,
            }
        })
        .collect()
}

/// Puts a record back where it was, so it is checked and reported again.
pub fn put_back_set_aside_install(history_root: &Path, record: &Path) -> Result<(), String> {
    if !set_aside_installs(history_root).iter().any(|r| r == record) {
        return Err(format!("{} was not set aside here", record.display()));
    }
    move_record(
        record,
        &history_root.join(record.file_name().ok_or("no record name")?),
    )
}

/// The interrupted installs that cannot be checked because their folder is
/// gone or unsafe. Read-only.
pub fn unreachable_installs(history_root: &Path) -> Vec<UnreachableInstall> {
    discover_pending_operations(history_root)
        .iter()
        .filter_map(|pending| pending.journal_path.to_path_buf().ok())
        .filter_map(|record| review_unreachable_install(history_root, &record).ok())
        .filter(|install| root_is_unreachable(&install.install_folder))
        .collect()
}

fn is_plain_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Never overwrites; both folders are flushed afterwards.
fn move_record(from: &Path, to: &Path) -> Result<(), String> {
    let parent = to.parent().ok_or("no folder")?;
    if !is_plain_folder(parent) {
        return Err(format!("{} is not a plain folder", parent.display()));
    }
    rename_no_replace(from, to).map_err(|e| format!("{}: {e}", to.display()))?;
    for folder in [from.parent(), Some(parent)].into_iter().flatten() {
        let _ = std::fs::File::open(folder).and_then(|f| f.sync_all());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_oversized_record_is_refused_before_it_is_read() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join(SET_ASIDE);
        std::fs::create_dir(&folder).unwrap();
        let record = folder.join(format!("huge{PENDING}"));
        let file = std::fs::File::create(&record).unwrap();
        file.set_len(SHARED_MAX_JOURNAL_BYTES).unwrap();
        digest(&record).expect("the largest a record may be");
        file.set_len(SHARED_MAX_JOURNAL_BYTES + 1).unwrap();
        let refused = digest(&record).unwrap_err();
        assert!(refused.contains("size or kind"), "{refused}");
        // History still lists it, as one that cannot be read.
        let listed = review_set_aside_installs(temp.path());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].install_folder, None);
        assert!(!listed[0].folder_is_back);
        assert_eq!(
            std::fs::metadata(&record).unwrap().len(),
            SHARED_MAX_JOURNAL_BYTES + 1
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_record_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        std::fs::write(&real, "{}").unwrap();
        let link = temp.path().join(format!("link{PENDING}"));
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(digest(&link).is_err());
    }
}
