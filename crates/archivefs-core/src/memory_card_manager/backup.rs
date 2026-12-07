//! Verified backup of a memory-card file.
//!
//! A backup is a separate copy in an EmuWiz-owned folder with a small JSON
//! record beside it. It is kept only if the copy reads back with the same
//! SHA-256 as the card, and the card still has that SHA-256 after the copy
//! (so a card an emulator was writing during the copy is never kept as a
//! "backup"). The card itself is only ever read.

use super::{
    CardError, CardFormat, io_error, read_card_bytes, report_bytes, sha256_hex, write_new_file,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Who a backup is for, which decides whether EmuWiz may ever remove it by
/// itself (see [`super::retention`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupKind {
    /// Asked for by the person. Older records without a kind are these:
    /// EmuWiz never removes one by itself.
    #[default]
    Manual,
    /// Made by EmuWiz itself around a change; kept by the retention policy.
    Automatic,
    /// A Cheat Finder session's card, kept until the player recovers its
    /// saves or discards it.
    RecoveryCopy,
}

impl BackupKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "made by you",
            Self::Automatic => "made by EmuWiz",
            Self::RecoveryCopy => "Cheat Finder recovery copy",
        }
    }
}

/// The record written beside each backup (`<backup>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardBackup {
    pub format_version: u32,
    #[serde(with = "crate::save_library::path_text::one")]
    pub source: PathBuf,
    #[serde(with = "crate::save_library::path_text::one")]
    pub backup_file: PathBuf,
    pub size_bytes: u64,
    pub sha256: String,
    pub created_unix_seconds: u64,
    /// What the card was when it was backed up, for display.
    pub card_kind: String,
    pub save_names: Vec<String>,
    /// The storage the card was on, so that a card that is missing later is
    /// put back only on that. Nothing in older records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_storage: Option<SourceStorage>,
    #[serde(default)]
    pub kind: BackupKind,
    /// Set when this is not a copy of the card but the card repaired: it is
    /// put on the card only while the card is still exactly what was repaired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<CardRepair>,
}

/// What a repaired copy of a card was made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardRepair {
    /// The save whose folder records were rewritten.
    pub save_name: String,
    /// The card it was made from; any other card is not replaced by it.
    pub card_sha256: String,
    /// Pages of the card that differ.
    pub changed_pages: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStorage {
    #[serde(with = "crate::save_library::path_text::one")]
    pub mount_point: PathBuf,
    /// Only where it can be verified again (ext4).
    pub filesystem_id: Option<u64>,
}

impl SourceStorage {
    /// Of the folder a card is in.
    pub(super) fn of(card: &Path) -> Option<Self> {
        let folder = fs::canonicalize(card.parent()?).ok()?;
        let open = crate::safe_read::open_directory_no_symlinks(&folder).ok()?;
        Some(Self {
            mount_point: crate::save_library::storage::Mounts::live().mount_point(&folder)?,
            filesystem_id: crate::recovery::disk_identity::verifiable_id(&open, &folder),
        })
    }
}

impl CardBackup {
    pub fn record_file(&self) -> PathBuf {
        record_path(&self.backup_file)
    }
}

pub(super) fn record_path(backup_file: &Path) -> PathBuf {
    let mut name = backup_file.as_os_str().to_os_string();
    name.push(".json");
    PathBuf::from(name)
}

/// `<data dir>/memory-card-backups`: kept apart from per-game snapshots.
pub fn default_backup_root() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("memory-card-backups"))
}

/// Copies `card` into `backup_root` and verifies the copy. Read-only for the
/// card; never overwrites an existing backup.
pub fn backup_card(card: &Path, backup_root: &Path) -> Result<CardBackup, CardError> {
    let bytes = read_card_bytes(card)?;
    write_backup(card, backup_root, bytes, BackupKind::Manual)
}

/// Room left beside a new backup, so that a backup never fills the disk.
pub const SPACE_MARGIN: u64 = 64 * 1024 * 1024;

/// As [`backup_card`], for a backup EmuWiz makes by itself: when a verified
/// backup with exactly this content is already in `backup_root`, that one is
/// returned and nothing is written (`false`); otherwise free space is checked
/// first and a new backup of `kind` is made (`true`).
pub fn backup_card_reusing(
    card: &Path,
    backup_root: &Path,
    kind: BackupKind,
    space: &dyn crate::save_snapshots::tree_restore::safety::RestoreSpaceProvider,
) -> Result<(CardBackup, bool), CardError> {
    let bytes = read_card_bytes(card)?;
    let sha256 = sha256_hex(&bytes);
    for existing in list_backups(backup_root) {
        if existing.sha256 == sha256
            && read_card_bytes(&existing.backup_file).is_ok_and(|copy| sha256_hex(&copy) == sha256)
        {
            return Ok((existing, false));
        }
    }
    super::retention::ensure_space(space, backup_root, bytes.len() as u64)?;
    write_backup(card, backup_root, bytes, kind).map(|backup| (backup, true))
}

fn write_backup(
    card: &Path,
    backup_root: &Path,
    bytes: Vec<u8>,
    kind: BackupKind,
) -> Result<CardBackup, CardError> {
    let sha256 = sha256_hex(&bytes);
    let report = report_bytes(card, &bytes);
    if report.format == CardFormat::NotACard {
        return Err(CardError::NotACard(report.notes.join("; ")));
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(backup_root)
        .map_err(|error| io_error("cannot create", backup_root, error))?;
    let created_unix_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let file_name = card
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "card".into());
    let backup_file = backup_root.join(format!(
        "{created_unix_seconds}-{}-{file_name}",
        &sha256[..12]
    ));
    write_new_file(&backup_file, &bytes)?;
    let verified = (|| {
        let copy = read_card_bytes(&backup_file)?;
        if sha256_hex(&copy) != sha256 {
            return Err(CardError::VerificationFailed(
                "the backup does not read back identical to the card".into(),
            ));
        }
        let again = read_card_bytes(card)?;
        if sha256_hex(&again) != sha256 {
            return Err(CardError::Refused(
                "the card changed while it was being copied (is its emulator running?). \
                 No backup was kept; try again when the emulator is closed"
                    .into(),
            ));
        }
        Ok(())
    })();
    if let Err(error) = verified {
        let _ = fs::remove_file(&backup_file);
        return Err(error);
    }
    let backup = CardBackup {
        format_version: 1,
        source: card.to_path_buf(),
        backup_file: backup_file.clone(),
        size_bytes: bytes.len() as u64,
        sha256,
        created_unix_seconds,
        card_kind: report.format.label().to_string(),
        save_names: report.saves.iter().map(|save| save.name.clone()).collect(),
        source_storage: SourceStorage::of(card),
        kind,
        repair: None,
    };
    let record = serde_json::to_vec_pretty(&backup)
        .map_err(|error| CardError::Io(format!("cannot write the backup record: {error}")))?;
    if let Err(error) = write_new_file(&backup.record_file(), &record) {
        let _ = fs::remove_file(&backup_file);
        return Err(error);
    }
    Ok(backup)
}

/// Makes a repaired copy of a PS2 `card` in which the save `save_name` can be
/// found by games again (its folder records rewritten as the console writes
/// them) and keeps it in `backup_root` like a backup, verified. The card is
/// only read. Putting it on the card is the ordinary restore of that record
/// (`restore::preview` and `restore::restore`): the card as it is then is
/// backed up and verified first, and Undo puts it back. That restore refuses
/// if the card is no longer exactly the card that was repaired.
pub fn repaired_backup(
    card: &Path,
    save_name: &str,
    backup_root: &Path,
) -> Result<CardBackup, CardError> {
    let original = read_card_bytes(card)?;
    let card_sha256 = sha256_hex(&original);
    let (image, changed_pages) = super::ps2::repaired_image(card, &original, save_name)?;
    let sha256 = sha256_hex(&image);
    let report = report_bytes(card, &image);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(backup_root)
        .map_err(|error| io_error("cannot create", backup_root, error))?;
    let created_unix_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let file_name = card
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "card".into());
    let backup_file = backup_root.join(format!(
        "{created_unix_seconds}-{}-repaired-{file_name}",
        &sha256[..12]
    ));
    write_new_file(&backup_file, &image)?;
    let verified = (|| {
        if sha256_hex(&read_card_bytes(&backup_file)?) != sha256 {
            return Err(CardError::VerificationFailed(
                "the repaired copy does not read back identical".into(),
            ));
        }
        if sha256_hex(&read_card_bytes(card)?) != card_sha256 {
            return Err(CardError::Refused(
                "the card changed while it was being read (is its emulator running?). \
                 Nothing was kept; try again when the emulator is closed"
                    .into(),
            ));
        }
        Ok(())
    })();
    if let Err(error) = verified {
        let _ = fs::remove_file(&backup_file);
        return Err(error);
    }
    let backup = CardBackup {
        format_version: 1,
        source: card.to_path_buf(),
        backup_file: backup_file.clone(),
        size_bytes: image.len() as u64,
        sha256,
        created_unix_seconds,
        card_kind: report.format.label().to_string(),
        save_names: report.saves.iter().map(|save| save.name.clone()).collect(),
        source_storage: SourceStorage::of(card),
        // Asked for by the person: retention never removes it by itself.
        kind: BackupKind::Manual,
        repair: Some(CardRepair {
            save_name: save_name.to_string(),
            card_sha256,
            changed_pages,
        }),
    };
    let record = serde_json::to_vec_pretty(&backup)
        .map_err(|error| CardError::Io(format!("cannot write the backup record: {error}")))?;
    if let Err(error) = write_new_file(&backup.record_file(), &record) {
        let _ = fs::remove_file(&backup_file);
        return Err(error);
    }
    Ok(backup)
}

/// Removes a repaired copy that was made for a repair that did not happen (the
/// restore was refused, the preview failed, or the person said no), so it does
/// not sit among the backups unused. Returns whether it was removed.
///
/// Only that kind of copy goes: one with a repair record, made by
/// [`repaired_backup`] (its name says `-repaired-`), directly in `backup_root`,
/// and still reading back as exactly what its record says. A copy that a
/// change journal names (a repair that was applied, or one that was cut short
/// and may need recovery) is kept, and so is every ordinary backup.
pub fn discard_unused_repair(
    backup: &CardBackup,
    backup_root: &Path,
    journal_dir: &Path,
) -> Result<bool, CardError> {
    if backup.repair.is_none() {
        return Ok(false);
    }
    let file = &backup.backup_file;
    let in_root = file
        .parent()
        .zip(fs::canonicalize(backup_root).ok())
        .is_some_and(|(parent, root)| fs::canonicalize(parent).is_ok_and(|parent| parent == root));
    let named = file
        .file_name()
        .is_some_and(|name| name.to_string_lossy().contains("-repaired-"));
    if !in_root || !named {
        return Ok(false);
    }
    let is_ours = fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file())
        && read_card_bytes(file).is_ok_and(|bytes| sha256_hex(&bytes) == backup.sha256);
    if !is_ours {
        return Ok(false);
    }
    // Any journal that names the copy decides: it is evidence or recovery.
    // Journals are decoded and their paths compared (a file name with a quote,
    // backslash or newline is escaped in the JSON, so a byte search misses
    // it). A journal that cannot be read or decoded cannot be shown not to
    // name the copy, so the copy stays.
    let Some(wanted) = file.to_str() else {
        return Ok(false);
    };
    match fs::read_dir(journal_dir) {
        Ok(entries) => {
            for entry in entries {
                let path = entry
                    .map_err(|error| io_error("cannot read", journal_dir, error))?
                    .path();
                let Ok(bytes) = fs::read(&path) else {
                    return Ok(false);
                };
                let Ok(journal) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                    return Ok(false);
                };
                if json_names_path(&journal, wanted) {
                    return Ok(false);
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error("cannot read", journal_dir, error)),
    }
    fs::remove_file(backup.record_file())
        .map_err(|error| io_error("cannot remove", &backup.record_file(), error))?;
    fs::remove_file(file).map_err(|error| io_error("cannot remove", file, error))?;
    Ok(true)
}

/// Whether any string anywhere in the decoded journal is exactly `path`.
fn json_names_path(value: &serde_json::Value, path: &str) -> bool {
    match value {
        serde_json::Value::String(text) => text == path,
        serde_json::Value::Array(items) => items.iter().any(|item| json_names_path(item, path)),
        serde_json::Value::Object(map) => map.values().any(|item| json_names_path(item, path)),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    /// The card still has exactly the backed-up content.
    Unchanged,
    /// The card has been written since the backup (normal after playing).
    ChangedSinceBackup,
    Missing,
    /// It was not looked at, for the storage it is on.
    NotRead,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackupCheck {
    /// The backup file still has the size and SHA-256 its record states.
    pub backup_intact: bool,
    pub source: SourceState,
    pub detail: String,
}

pub fn load_backup(record_file: &Path) -> Result<CardBackup, CardError> {
    let metadata = fs::symlink_metadata(record_file)
        .map_err(|error| io_error("cannot read", record_file, error))?;
    if !metadata.is_file() || metadata.len() > 1024 * 1024 {
        return Err(CardError::NotAFile(record_file.to_path_buf()));
    }
    let bytes =
        fs::read(record_file).map_err(|error| io_error("cannot read", record_file, error))?;
    let mut backup: CardBackup = serde_json::from_slice(&bytes)
        .map_err(|error| CardError::Io(format!("not a backup record: {error}")))?;
    if backup.format_version != 1 {
        return Err(CardError::Unsupported(format!(
            "backup record version {}",
            backup.format_version
        )));
    }
    // The copy is the file beside the record, wherever the folder now is.
    if let (Some(folder), Some(name)) = (record_file.parent(), backup.backup_file.file_name()) {
        backup.backup_file = folder.join(name);
    }
    Ok(backup)
}

/// Re-reads a backup and compares it with its record and with the card.
pub fn verify_backup(record_file: &Path) -> Result<BackupCheck, CardError> {
    verify_backup_where(record_file, &|_| Ok(()))
}

/// Like [`verify_backup`], but looks at the card only if `allowed` says it may
/// be read.
pub(crate) fn verify_backup_where(
    record_file: &Path,
    allowed: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<BackupCheck, CardError> {
    let backup = load_backup(record_file)?;
    let backup_intact = read_card_bytes(&backup.backup_file).is_ok_and(|copy| {
        copy.len() as u64 == backup.size_bytes && sha256_hex(&copy) == backup.sha256
    });
    let may_read = allowed(&backup.source);
    let source = match may_read.is_ok().then(|| read_card_bytes(&backup.source)) {
        None => SourceState::NotRead,
        Some(Ok(card)) if sha256_hex(&card) == backup.sha256 => SourceState::Unchanged,
        Some(Ok(_)) => SourceState::ChangedSinceBackup,
        Some(Err(_)) => SourceState::Missing,
    };
    let detail = match (backup_intact, source) {
        (false, _) => "The backup file is missing or no longer matches its record.".to_string(),
        (true, SourceState::Unchanged) => {
            "The backup is intact and the card still has exactly this content.".to_string()
        }
        (true, SourceState::ChangedSinceBackup) => {
            "The backup is intact. The card has been written since it was made.".to_string()
        }
        (true, SourceState::Missing) => {
            "The backup is intact. The card it was made from is no longer at its path.".to_string()
        }
        (true, SourceState::NotRead) => format!(
            "The backup is intact. The card it was made from was not compared: {}.",
            may_read.err().unwrap_or_default()
        ),
    };
    Ok(BackupCheck {
        backup_intact,
        source,
        detail,
    })
}

/// Every backup recorded in `backup_root`, newest first.
pub fn list_backups(backup_root: &Path) -> Vec<CardBackup> {
    let mut backups: Vec<CardBackup> = fs::read_dir(backup_root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .filter_map(|path| load_backup(&path).ok())
        .collect();
    backups.sort_by(|left, right| {
        right
            .created_unix_seconds
            .cmp(&left.created_unix_seconds)
            .then_with(|| left.backup_file.cmp(&right.backup_file))
    });
    backups
}
