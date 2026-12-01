//! Restores a whole card from a verified backup, with Undo.
//!
//! The card is replaced by the same guarded path a PCSX2 save insert uses
//! (`memory_card_inventory::restore_guard`): operation lock, kernel leases,
//! process scan, a verified backup of what is on the card now, a durable
//! journal, one atomic exchange, a re-read, Undo and crash recovery. This
//! module only says what the card becomes, and which emulators may hold it.

use super::backup::{CardBackup, load_backup, record_path};
use super::{CardError, CardFormat, CardHealth, io_error, read_card_bytes, report_bytes};
use super::{sha256_hex, write_new_file};
use crate::memory_card_inventory::restore_guard::{
    self, CardChange, CardWriteLease, ProcScanQuiescence, Ps2RecoveryOutcome, Ps2RestoreDiscovery,
    Ps2RestoreGuardOptions,
};
use crate::memory_card_inventory::{
    MemoryCardHealth, MemoryCardInventory, Ps2PsuRestoreError, inspect_memory_card_bytes,
};
use crate::save_library::storage::Guard;
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};
use std::cell::Cell;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// Every emulator that may keep a PS1 or PS2 card in memory and write it back
/// later. All are asked about, whichever folder the card is in: a card can be
/// opened from anywhere.
const EMULATORS: [&str; 5] = [
    "pcsx2",
    "duckstation",
    "retroarch",
    "rpcs3",
    "other playstation",
];

/// Asks about every emulator in [`EMULATORS`]; the most worrying answer wins.
struct AnyEmulator<'a> {
    inner: &'a dyn QuiescenceProvider,
    running: Cell<Option<&'static str>>,
}

impl<'a> AnyEmulator<'a> {
    fn new(inner: &'a dyn QuiescenceProvider) -> Self {
        Self {
            inner,
            running: Cell::new(None),
        }
    }

    fn worst(
        &self,
        binding: &DirectorySaveBinding,
        ask: &dyn Fn(&DirectorySaveBinding) -> EmulatorQuiescence,
    ) -> EmulatorQuiescence {
        let rank = |state| match state {
            EmulatorQuiescence::Closed => 0,
            EmulatorQuiescence::Unknown => 1,
            EmulatorQuiescence::CardInUse => 2,
            EmulatorQuiescence::Running => 3,
        };
        let mut worst = EmulatorQuiescence::Closed;
        for emulator in EMULATORS {
            let mut binding = binding.clone();
            binding.emulator = emulator.to_string();
            let state = ask(&binding);
            if state == EmulatorQuiescence::Running && self.running.get().is_none() {
                self.running.set(Some(emulator));
            }
            if rank(state) > rank(worst) {
                worst = state;
            }
        }
        worst
    }

    /// The engine's error in the words of a card, not of a PS2 insert.
    fn explain(&self, error: Ps2PsuRestoreError) -> CardError {
        match error {
            Ps2PsuRestoreError::EmulatorRunning => {
                let who = match self.running.get() {
                    Some("pcsx2") => "PCSX2",
                    Some("duckstation") => "DuckStation",
                    Some("retroarch") => "RetroArch",
                    Some("rpcs3") => "RPCS3",
                    _ => "An emulator that uses memory cards",
                };
                CardError::Refused(format!(
                    "{who} is running. Close it and try again; the card was not changed"
                ))
            }
            Ps2PsuRestoreError::EmulatorStateUnknown => CardError::Refused(
                "EmuWiz could not tell whether an emulator is using the card, so it was not \
                 changed"
                    .into(),
            ),
            Ps2PsuRestoreError::SourceChanged => {
                CardError::Refused("the backup changed after it was shown".into())
            }
            Ps2PsuRestoreError::CardChanged => {
                CardError::Refused("the card changed after it was shown; look at it again".into())
            }
            Ps2PsuRestoreError::StaleUndo => CardError::Refused(
                "Undo is not possible: the card changed since, or was already undone".into(),
            ),
            Ps2PsuRestoreError::BackupExists(path) => CardError::DestinationExists(path),
            Ps2PsuRestoreError::Io(error) => CardError::Io(error),
            Ps2PsuRestoreError::VerificationFailed(why) => CardError::VerificationFailed(why),
            Ps2PsuRestoreError::InvalidPlan(why) => CardError::Refused(why),
            other => CardError::Refused(other.to_string()),
        }
    }
}

impl QuiescenceProvider for AnyEmulator<'_> {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.worst(binding, &|binding| self.inner.observe(binding))
    }

    fn observe_under_card_lease(
        &self,
        binding: &DirectorySaveBinding,
        lease: &CardWriteLease,
    ) -> EmulatorQuiescence {
        self.worst(binding, &|binding| {
            self.inner.observe_under_card_lease(binding, lease)
        })
    }
}

/// Where EmuWiz keeps what a change needs; nothing is written elsewhere
/// except the card itself and its staging file beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    /// The backup of the card as it is now goes here, beside the others.
    pub backups: PathBuf,
    /// Journals, one per change: what Undo and recovery read.
    pub journals: PathBuf,
}

impl Places {
    pub fn standard() -> crate::Result<Self> {
        Ok(Self {
            backups: super::backup::default_backup_root()?,
            journals: crate::app_dirs::data_path("card-change-journals")?,
        })
    }

    fn make(&self) -> Result<(), CardError> {
        for folder in [&self.backups, &self.journals] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder)
                .map_err(|error| io_error("cannot create", folder, error))?;
        }
        Ok(())
    }
}

/// What a restore would do, from one read of the backup and of the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePreview {
    pub backup: CardBackup,
    pub card: PathBuf,
    pub format: CardFormat,
    /// Saves that come back, and those on the card now that are not in the
    /// backup (they stay in the backup made first).
    pub saves_after: Vec<String>,
    pub saves_lost: Vec<String>,
    /// The card cannot be read now; what is on it is kept as it is.
    pub card_unreadable: bool,
    card_sha256: String,
    card_size: u64,
}

/// Reads a backup and the card it would replace. Writes nothing.
///
/// `card` is the card to replace; the backup's own card when it is `None`.
pub fn preview(
    record_file: &Path,
    card: Option<&Path>,
    guard: &Guard,
) -> Result<RestorePreview, CardError> {
    local(guard, record_file)?;
    let backup = load_backup(record_file)?;
    let chosen = card.unwrap_or(&backup.source);
    local(guard, &backup.backup_file)?;
    local(guard, chosen)?;
    let card = real_place(chosen)?;
    local(guard, &card)?;
    let content = verified_backup(&backup)?;
    let report = report_bytes(&backup.backup_file, &content);
    if !matches!(
        report.format,
        CardFormat::Ps1Raw | CardFormat::Ps2WithEcc | CardFormat::Ps2DataOnly
    ) {
        return Err(CardError::Unsupported(format!(
            "{} is not restored over a card",
            report.format.label()
        )));
    }
    let inspected = inspect_memory_card_bytes(&card, &content);
    if report.health != CardHealth::Healthy || inspected.health != MemoryCardHealth::Healthy {
        return Err(CardError::Refused(format!(
            "the backup is intact, but the card in it is not read without warnings: {}",
            report.notes.join("; ")
        )));
    }
    let now = read_card_bytes(&card)?;
    let now_report = report_bytes(&card, &now);
    let card_unreadable =
        now_report.format == CardFormat::NotACard || now_report.health != CardHealth::Healthy;
    // A damaged card is replaced only where the backup came from; anywhere
    // else it must be a card of the same kind.
    let own_place = real_place(&backup.source).is_ok_and(|source| source == card);
    if now_report.format != report.format
        && !(own_place && now_report.format == CardFormat::NotACard)
    {
        return Err(CardError::Refused(format!(
            "the backup is a {}, and the file there is: {}",
            report.format.label(),
            now_report.format.label()
        )));
    }
    if now.len() != content.len() {
        return Err(CardError::Refused(format!(
            "the card is {} bytes and the backup {}; only a card of the same size is replaced",
            now.len(),
            content.len()
        )));
    }
    let saves_after: Vec<String> = report.saves.iter().map(|save| save.name.clone()).collect();
    let saves_lost = now_report
        .saves
        .iter()
        .map(|save| save.name.clone())
        .filter(|name| !saves_after.contains(name))
        .collect();
    Ok(RestorePreview {
        format: report.format,
        saves_after,
        saves_lost,
        card_unreadable,
        card_sha256: sha256_hex(&now),
        card_size: now.len() as u64,
        backup,
        card,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    pub card: PathBuf,
    /// The card as it was before, verified.
    pub previous: PathBuf,
    pub journal: PathBuf,
    /// Something that does not undo the restore but should be said.
    pub notice: Option<String>,
}

/// Puts the previewed backup on the card. The card as it is now is backed up
/// first; a running emulator, an open card or any change since the preview
/// refuses it.
pub fn restore(
    preview: &RestorePreview,
    places: &Places,
    guard: &Guard,
) -> Result<Restored, CardError> {
    restore_with(preview, places, guard, &ProcScanQuiescence::new())
}

pub(crate) fn restore_with(
    preview: &RestorePreview,
    places: &Places,
    guard: &Guard,
    quiescence: &dyn QuiescenceProvider,
) -> Result<Restored, CardError> {
    local(guard, &preview.card)?;
    local(guard, &preview.backup.backup_file)?;
    for folder in [&places.backups, &places.journals] {
        // Not made yet, perhaps: what it would be made in decides.
        let there = folder.ancestors().find(|at| at.exists());
        local(guard, there.unwrap_or(folder))?;
    }
    if preview.card_sha256 == preview.backup.sha256 {
        return Err(CardError::Refused(
            "the card already has exactly this content".into(),
        ));
    }
    places.make()?;
    local(guard, &places.backups)?;
    local(guard, &places.journals)?;
    let now = restore_guard::unix_now();
    let name = preview
        .card
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "card".into());
    let previous = places.backups.join(format!(
        "{now}-{}-before-restore-{name}",
        &preview.card_sha256[..12]
    ));
    let change = WholeCard {
        preview,
        previous: &previous,
        label: format!("Restore of {name}"),
    };
    let any = AnyEmulator::new(quiescence);
    let done = restore_guard::apply_card_change(
        &change,
        &any,
        &Ps2RestoreGuardOptions {
            journal_dir: places.journals.clone(),
            unix_seconds: now,
        },
    )
    .map_err(|error| any.explain(error))?;
    let notice = record_previous(preview, &previous, now).err().map(|error| {
        format!(
            "The previous card is kept at {}, but is not in the list of backups: {error}",
            previous.display()
        )
    });
    Ok(Restored {
        card: preview.card.clone(),
        previous,
        journal: done.journal_path,
        notice,
    })
}

/// Lists the previous card among the backups, like any other.
fn record_previous(preview: &RestorePreview, previous: &Path, now: u64) -> Result<(), CardError> {
    let bytes = read_card_bytes(previous)?;
    let report = report_bytes(previous, &bytes);
    let record = CardBackup {
        format_version: 1,
        source: preview.card.clone(),
        backup_file: previous.to_path_buf(),
        size_bytes: bytes.len() as u64,
        sha256: sha256_hex(&bytes),
        created_unix_seconds: now,
        card_kind: report.format.label().to_string(),
        save_names: report.saves.iter().map(|save| save.name.clone()).collect(),
    };
    let record = serde_json::to_vec_pretty(&record)
        .map_err(|error| CardError::Io(format!("cannot write the backup record: {error}")))?;
    write_new_file(&record_path(previous), &record)
}

/// Every change made, with whether it can be undone.
pub fn changes(places: &Places) -> Ps2RestoreDiscovery {
    restore_guard::discover_ps2_restore_journals(&places.journals)
}

/// Puts back the card as it was before a change. Refused when the card was
/// changed since, or is in use.
pub fn undo(journal: &Path, guard: &Guard) -> Result<(), CardError> {
    undo_with(journal, guard, &ProcScanQuiescence::new())
}

pub(crate) fn undo_with(
    journal: &Path,
    guard: &Guard,
    quiescence: &dyn QuiescenceProvider,
) -> Result<(), CardError> {
    let any = AnyEmulator::new(quiescence);
    let recorded =
        restore_guard::load_ps2_restore_journal(journal).map_err(|error| any.explain(error))?;
    local(guard, &recorded.card_path)?;
    local(guard, &recorded.backup_path)?;
    restore_guard::undo_ps2_psu_restore_guarded(journal, &any, restore_guard::unix_now())
        .map_err(|error| any.explain(error))
}

/// Judges a change that was interrupted. Never writes the card.
pub fn recover(journal: &Path, guard: &Guard) -> Result<Ps2RecoveryOutcome, CardError> {
    let explain = |error: Ps2PsuRestoreError| CardError::Refused(error.to_string());
    let recorded = restore_guard::load_ps2_restore_journal(journal).map_err(explain)?;
    local(guard, &recorded.card_path)?;
    local(guard, &recorded.backup_path)?;
    restore_guard::recover_ps2_psu_restore(journal, restore_guard::unix_now()).map_err(explain)
}

fn local(guard: &Guard, path: &Path) -> Result<(), CardError> {
    guard.require_local(path).map_err(CardError::Refused)
}

/// The card with its folder resolved, so that what is checked is what is
/// replaced. The card itself must not be a link.
fn real_place(card: &Path) -> Result<PathBuf, CardError> {
    let (Some(folder), Some(name)) = (card.parent(), card.file_name()) else {
        return Err(CardError::NotAFile(card.to_path_buf()));
    };
    Ok(fs::canonicalize(folder)
        .map_err(|error| io_error("cannot read", folder, error))?
        .join(name))
}

fn verified_backup(backup: &CardBackup) -> Result<Vec<u8>, CardError> {
    let content = read_card_bytes(&backup.backup_file)?;
    if content.len() as u64 != backup.size_bytes || sha256_hex(&content) != backup.sha256 {
        return Err(CardError::Refused(
            "the backup no longer matches its record, so it is not restored".into(),
        ));
    }
    Ok(content)
}

struct WholeCard<'a> {
    preview: &'a RestorePreview,
    previous: &'a Path,
    label: String,
}

impl CardChange for WholeCard<'_> {
    fn card_path(&self) -> &Path {
        &self.preview.card
    }
    fn card_sha256(&self) -> &str {
        &self.preview.card_sha256
    }
    fn card_size(&self) -> u64 {
        self.preview.card_size
    }
    fn source_path(&self) -> &Path {
        &self.preview.backup.backup_file
    }
    fn source_sha256(&self) -> &str {
        &self.preview.backup.sha256
    }
    fn backup_path(&self) -> &Path {
        self.previous
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn file_count(&self) -> usize {
        self.preview.saves_after.len()
    }
    fn allowed(&self) -> Result<(), Ps2PsuRestoreError> {
        Ok(())
    }
    fn candidate(&self, _: &[u8]) -> Result<Vec<u8>, Ps2PsuRestoreError> {
        verified_backup(&self.preview.backup).map_err(|_| Ps2PsuRestoreError::SourceChanged)
    }
    fn accepts(&self, _: &MemoryCardInventory, path: &Path) -> bool {
        // The whole card is known, so the check is exact.
        read_card_bytes(path).is_ok_and(|bytes| sha256_hex(&bytes) == self.preview.backup.sha256)
    }
}
