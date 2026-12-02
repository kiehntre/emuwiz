//! Puts a card where there is none, with Undo back to nothing.
//!
//! The same journal, lock, emulator checks and lease as a replacement, but
//! nothing is displaced: the new file is staged beside its place, verified,
//! then moved there only if that place is still empty (`RENAME_NOREPLACE`), so
//! a file that appeared meanwhile is never overwritten. Undo moves the file
//! aside and removes it only while it is exactly the file that was put there
//! and the backup it came from is still intact. Anything changed since, or
//! anything else at that place, is kept.
use super::*;

/// A card to put where there is none.
pub(crate) struct NewCard<'a> {
    pub(crate) card: &'a Path,
    /// The folder it goes into (device and inode), as it was shown or made.
    pub(crate) folder: (u64, u64),
    pub(crate) storage: Option<crate::memory_card_manager::backup::SourceStorage>,
    /// The verified backup it comes from, which Undo relies on.
    pub(crate) source: &'a Path,
    pub(crate) source_sha256: &'a str,
    pub(crate) size: u64,
    pub(crate) label: &'a str,
    pub(crate) file_count: usize,
}

const NOTHING: FileIdentity = FileIdentity {
    device: 0,
    inode: 0,
    size: 0,
    mtime_seconds: 0,
    mtime_nanoseconds: 0,
};

/// Moves `from` to `to`, which must not exist.
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let text = |path: &Path| {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::other("path contains NUL"))
    };
    let (from, to) = (text(from)?, text(to)?);
    // SAFETY: both pointers are valid NUL-terminated strings for the call.
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn move_error(error: std::io::Error, taken: Ps2PsuRestoreError) -> Ps2PsuRestoreError {
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        taken
    } else if exchange_unsupported(&error) {
        Ps2PsuRestoreError::UnsupportedAtomicExchange
    } else {
        restore_error(error)
    }
}

fn sync_folder(folder: &Path) -> Result<(), Ps2PsuRestoreError> {
    fs::File::open(folder)
        .and_then(|folder| folder.sync_all())
        .map_err(restore_error)
}

fn leads_to(folder: &Path, expected: (u64, u64)) -> bool {
    fs::symlink_metadata(folder).is_ok_and(|now| (now.dev(), now.ino()) == expected)
}

fn is_exactly(path: &Path, identity: Option<FileIdentity>, sha: Option<&str>) -> bool {
    identity.is_some()
        && path_identity(path).ok() == identity
        && fs::read(path).is_ok_and(|bytes| Some(sha256_hex(&bytes).as_str()) == sha)
}

/// Holds a lease on `file` if the system grants one.
fn lease(
    file: &Path,
    identity: FileIdentity,
    changed: Ps2PsuRestoreError,
) -> Result<Option<CardWriteLease>, Ps2PsuRestoreError> {
    match CardWriteLease::acquire(file, Some(identity)) {
        CardLeaseAttempt::Held(lease) => Ok(Some(lease)),
        CardLeaseAttempt::Writers => Err(Ps2PsuRestoreError::CardInUse),
        CardLeaseAttempt::Changed => Err(changed),
        CardLeaseAttempt::Unavailable => Ok(None),
    }
}

fn quiet(
    quiescence: &dyn QuiescenceProvider,
    binding: &DirectorySaveBinding,
    lease: Option<&CardWriteLease>,
    file: &Path,
) -> Result<(), Ps2PsuRestoreError> {
    check_quiescence(
        match lease {
            Some(lease) => quiescence.observe_under_card_lease(binding, lease),
            None => quiescence.observe(binding),
        },
        file,
    )
}

fn intact(lease: Option<&CardWriteLease>) -> bool {
    lease.is_none_or(CardWriteLease::intact)
}

struct Record<'a> {
    journal: Ps2RestoreJournal,
    path: &'a Path,
    seconds: u64,
}

impl Record<'_> {
    fn set(&mut self, phase: Ps2RestorePhase) -> Result<(), Ps2PsuRestoreError> {
        self.journal.phase = phase;
        self.journal.history.push((phase, self.seconds));
        persist_journal(self.path, &self.journal)
    }

    fn say(&mut self, phase: Ps2RestorePhase, text: String) -> Result<(), Ps2PsuRestoreError> {
        self.journal.detail = Some(text);
        self.set(phase)
    }
}

/// Returns the journal of the change.
pub(crate) fn create_with_hook(
    new: &NewCard<'_>,
    quiescence: &dyn QuiescenceProvider,
    options: &Ps2RestoreGuardOptions,
    hook: Hook<'_>,
) -> Result<PathBuf, Ps2PsuRestoreError> {
    validate_journal_dir(&options.journal_dir)?;
    if !new.card.is_absolute() || !new.source.is_absolute() || new.card == new.source {
        return Err(Ps2PsuRestoreError::InvalidPlan(
            "the card and its backup must be separate absolute paths".into(),
        ));
    }
    validate_restore_parent(new.card)?;
    let folder = new
        .card
        .parent()
        .ok_or_else(|| Ps2PsuRestoreError::InvalidPlan("card has no parent".into()))?;
    // Held until the end, so the drive it is on cannot be unmounted normally.
    let operation_lock = ownership::lock(new.card)?;
    if !operation_lock.is(new.folder) || !recovery_evidence::confirmed_absent(new.card) {
        return Err(Ps2PsuRestoreError::CardChanged);
    }
    // Early refusal only: there is no card to lease yet, so anything less than
    // a running emulator is judged on the staged file below.
    let folder_binding = ps2_card_binding(folder, new.label);
    if quiescence.observe(&folder_binding) == EmulatorQuiescence::Running {
        return Err(Ps2PsuRestoreError::EmulatorRunning);
    }
    let operation_id = new_operation_id(options.unix_seconds);
    let journal_path = options
        .journal_dir
        .join(format!("{JOURNAL_PREFIX}{operation_id}.json"));
    let mut record = Record {
        journal: Ps2RestoreJournal {
            version: JOURNAL_VERSION,
            operation_id,
            phase: Ps2RestorePhase::Intent,
            binding: ps2_card_binding(new.card, new.label),
            card_path: new.card.to_path_buf(),
            psu_path: new.source.to_path_buf(),
            psu_sha256: new.source_sha256.to_string(),
            backup_path: new.source.to_path_buf(),
            backup_sha256: None,
            original_sha256: String::new(),
            original_size: 0,
            original_identity: NOTHING,
            staged_path: None,
            staged_sha256: None,
            post_sha256: None,
            post_identity: None,
            undo_identity: None,
            save_display_name: new.label.to_string(),
            file_count: new.file_count,
            detail: None,
            history: vec![(Ps2RestorePhase::Intent, options.unix_seconds)],
            created: true,
            card_storage: new.storage.clone(),
        },
        path: &journal_path,
        seconds: options.unix_seconds,
    };
    persist_journal(&journal_path, &record.journal)?;
    let mut moved = false;
    match put(new, folder, &mut record, quiescence, hook, &mut moved) {
        Ok(()) => Ok(journal_path.clone()),
        #[cfg(test)]
        Err(Fail::Crash) => Err(Ps2PsuRestoreError::Io(SIMULATED_CRASH.into())),
        Err(Fail::Error(error)) => {
            let (phase, text) = if moved {
                // The new file is in place but could not be vouched for. It
                // may hold somebody's writing, so it is not taken away.
                (
                    Ps2RestorePhase::NeedsAttention,
                    format!(
                        "the card was put at {} but could not be checked ({error}); it is kept as it is",
                        new.card.display()
                    ),
                )
            } else {
                remove_owned_temp(&record.journal);
                let gone = record
                    .journal
                    .staged_path
                    .as_deref()
                    .is_none_or(recovery_evidence::confirmed_absent)
                    && leads_to(folder, new.folder);
                let phase = if gone {
                    Ps2RestorePhase::Abandoned
                } else {
                    Ps2RestorePhase::NeedsAttention
                };
                (phase, error.to_string())
            };
            match record.say(phase, text.clone()) {
                Ok(()) if moved => Err(Ps2PsuRestoreError::RecoveryRequired(text)),
                Ok(()) => Err(error),
                Err(other) => Err(Ps2PsuRestoreError::RecoveryRequired(format!(
                    "{error}; journal update failed: {other}. Journal retained at {}",
                    journal_path.display()
                ))),
            }
        }
    }
}

fn put(
    new: &NewCard<'_>,
    folder: &Path,
    record: &mut Record<'_>,
    quiescence: &dyn QuiescenceProvider,
    hook: Hook<'_>,
    moved: &mut bool,
) -> Result<(), Fail> {
    step(hook, Ps2RestoreStep::AfterIntent)?;
    let source = || -> Result<Vec<u8>, Ps2PsuRestoreError> {
        let bytes = read_source_card(new.source).map_err(|_| Ps2PsuRestoreError::SourceChanged)?;
        if bytes.len() as u64 != new.size || sha256_hex(&bytes) != new.source_sha256 {
            return Err(Ps2PsuRestoreError::SourceChanged);
        }
        Ok(bytes)
    };
    let content = source()?;
    let staged = folder.join(format!("{STAGE_PREFIX}{}.tmp", record.journal.operation_id));
    if staged == new.card {
        return Err(Ps2PsuRestoreError::InvalidPlan(
            "the card has the name of a staging file".into(),
        )
        .into());
    }
    record.journal.staged_path = Some(staged.clone());
    record.journal.staged_sha256 = Some(new.source_sha256.to_string());
    record.journal.post_sha256 = Some(new.source_sha256.to_string());
    record.journal.backup_sha256 = Some(new.source_sha256.to_string());
    record.set(Ps2RestorePhase::Intent)?;
    step(hook, Ps2RestoreStep::BeforeStageCreate)?;
    if !leads_to(folder, new.folder) {
        return Err(Ps2PsuRestoreError::CardChanged.into());
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged)
        .map_err(restore_error)?;
    file.write_all(&content).map_err(restore_error)?;
    file.sync_all().map_err(restore_error)?;
    // Known from here on, so that a refusal below can take it away again.
    let identity = path_identity(&staged)?;
    record.journal.post_identity = Some(identity);
    // What Undo would refuse is not put there.
    ownership::validate(&file)?;
    drop(file);
    let sound = |path: &Path| -> Result<bool, Ps2PsuRestoreError> {
        let card = inspect_memory_card(path).map_err(Ps2PsuRestoreError::Io)?;
        let bytes =
            read_source_card(path).map_err(|error| Ps2PsuRestoreError::Io(error.to_string()))?;
        Ok(card.health == MemoryCardHealth::Healthy
            && card.card_size_bytes == new.size
            && sha256_hex(&bytes) == new.source_sha256)
    };
    if !sound(&staged)? {
        return Err(Ps2PsuRestoreError::VerificationFailed(
            "the new card did not match the backup".into(),
        )
        .into());
    }
    record.set(Ps2RestorePhase::Staged)?;
    step(hook, Ps2RestoreStep::AfterStaged)?;

    record.set(Ps2RestorePhase::Publishing)?;
    let held = lease(&staged, identity, Ps2PsuRestoreError::CardChanged)?;
    // The staged file is the one that becomes the card.
    let binding = ps2_card_binding(&staged, new.label);
    quiet(quiescence, &binding, held.as_ref(), &staged)?;
    source()?;
    if !is_exactly(&staged, Some(identity), Some(new.source_sha256)) {
        return Err(Ps2PsuRestoreError::CardChanged.into());
    }
    step(hook, Ps2RestoreStep::BeforeRename)?;
    if !intact(held.as_ref()) {
        return Err(Ps2PsuRestoreError::CardInUse.into());
    }
    if !leads_to(folder, new.folder) {
        return Err(Ps2PsuRestoreError::CardChanged.into());
    }
    rename_noreplace(&staged, new.card)
        .map_err(|error| move_error(error, Ps2PsuRestoreError::CardChanged))?;
    *moved = true;
    step(hook, Ps2RestoreStep::AfterRename)?;
    sync_folder(folder)?;
    if path_identity(new.card)? != identity || !sound(new.card)? {
        return Err(Ps2PsuRestoreError::VerificationFailed(
            "the new card did not match the backup".into(),
        )
        .into());
    }
    record.set(Ps2RestorePhase::Published)?;
    Ok(())
}

/// Undo: the place is empty again. The caller holds the operation lock and has
/// just read the journal, which is `Published`.
pub(super) fn undo(
    journal_path: &Path,
    journal: Ps2RestoreJournal,
    quiescence: &dyn QuiescenceProvider,
    seconds: u64,
    hook: Hook<'_>,
) -> Result<(), Ps2PsuRestoreError> {
    let (Some(sha), Some(identity)) = (journal.post_sha256.clone(), journal.post_identity) else {
        return Err(Ps2PsuRestoreError::JournalCorrupt(
            "published journal lacks its recorded output".into(),
        ));
    };
    let card = journal.card_path.clone();
    let folder = card
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| Ps2PsuRestoreError::InvalidPlan("card has no parent".into()))?;
    if recovery_evidence::confirmed_absent(&card) {
        return Err(Ps2PsuRestoreError::StaleUndo);
    }
    validate_source_path(&card)
        .map_err(|error| Ps2PsuRestoreError::InvalidPlan(error.to_string()))?;
    {
        let file = fs::File::open(&card).map_err(restore_error)?;
        ownership::validate(&file)?;
    }
    if !is_exactly(&card, Some(identity), Some(&sha)) {
        return Err(Ps2PsuRestoreError::StaleUndo);
    }
    // What is taken away must still exist elsewhere.
    let kept = read_source_card(&journal.psu_path)
        .map_err(|_| Ps2PsuRestoreError::BackupVerificationFailed)?;
    if sha256_hex(&kept) != sha {
        return Err(Ps2PsuRestoreError::BackupVerificationFailed);
    }
    check_quiescence(observe_card_now(quiescence, &journal.binding, &card), &card)?;
    let aside = undo_temp_path(&folder, &journal.operation_id);
    if aside == card || !recovery_evidence::confirmed_absent(&aside) {
        return Err(Ps2PsuRestoreError::RecoveryRequired(format!(
            "{} is in the way of Undo",
            aside.display()
        )));
    }
    let mut record = Record {
        journal,
        path: journal_path,
        seconds,
    };
    record.journal.detail = None;
    record.set(Ps2RestorePhase::UndoIntent)?;
    let mut moved = false;
    let result = (|| -> Result<(), Fail> {
        let held = lease(&card, identity, Ps2PsuRestoreError::StaleUndo)?;
        quiet(quiescence, &record.journal.binding, held.as_ref(), &card)?;
        if !is_exactly(&card, Some(identity), Some(&sha)) {
            return Err(Ps2PsuRestoreError::StaleUndo.into());
        }
        step(hook, Ps2RestoreStep::BeforeUndoRename)?;
        if !intact(held.as_ref()) {
            return Err(Ps2PsuRestoreError::CardInUse.into());
        }
        rename_noreplace(&card, &aside)
            .map_err(|error| move_error(error, Ps2PsuRestoreError::StaleUndo))?;
        moved = true;
        step(hook, Ps2RestoreStep::AfterUndoRename)?;
        sync_folder(&folder)?;
        let same = is_exactly(&aside, Some(identity), Some(&sha));
        if !same || !intact(held.as_ref()) {
            // Not the file that was put there, or a program has it open for
            // writing: it goes back, unless something else is there by now.
            rename_noreplace(&aside, &card).map_err(|error| {
                Ps2PsuRestoreError::RecoveryRequired(format!(
                    "The card changed during Undo and could not be put back ({error}). It is kept at {}",
                    aside.display()
                ))
            })?;
            moved = false;
            sync_folder(&folder)?;
            return Err(if same {
                Ps2PsuRestoreError::CardInUse
            } else {
                Ps2PsuRestoreError::StaleUndo
            }
            .into());
        }
        fs::remove_file(&aside).map_err(restore_error)?;
        sync_folder(&folder)?;
        if !intact(held.as_ref()) {
            record.journal.detail = Some(
                "Undone. A program opened the card just as it was removed; what it writes is not \
                 kept. The content that was restored is still in its backup."
                    .into(),
            );
        }
        Ok(())
    })();
    match result {
        Ok(()) => record.set(Ps2RestorePhase::Undone),
        #[cfg(test)]
        Err(Fail::Crash) => Err(Ps2PsuRestoreError::Io(SIMULATED_CRASH.into())),
        Err(Fail::Error(error)) => {
            if moved {
                let text = format!(
                    "Undo moved the card to {} and then stopped: {error}",
                    aside.display()
                );
                record.say(Ps2RestorePhase::NeedsAttention, text.clone())?;
                return Err(Ps2PsuRestoreError::RecoveryRequired(text));
            }
            record.say(Ps2RestorePhase::Published, format!("undo refused: {error}"))?;
            Err(error)
        }
    }
}

/// What makes an interrupted change undecidable; see `recovery_evidence`.
pub(super) fn problem(journal: &Ps2RestoreJournal) -> Option<String> {
    if let Err(detail) = recovery_evidence::inspect(&journal.card_path) {
        return Some(detail);
    }
    let mut left = Vec::new();
    left.extend(journal.staged_path.clone());
    if journal.phase == Ps2RestorePhase::UndoIntent
        && let Some(folder) = journal.card_path.parent()
    {
        left.push(undo_temp_path(folder, &journal.operation_id));
    }
    for path in left {
        match recovery_evidence::inspect(&path) {
            Err(detail) => return Some(detail),
            Ok(None) => {}
            Ok(Some((identity, sha))) => {
                if Some(identity) != journal.post_identity
                    || Some(sha.as_str()) != journal.post_sha256.as_deref()
                {
                    return Some(format!(
                        "An unfinished or changed file is kept at {}; nothing was done with it.",
                        path.display()
                    ));
                }
            }
        }
    }
    None
}

/// Judges an interrupted change. Never writes a card: it removes only this
/// change's own staging file, once that is proven to be exactly that.
pub(super) fn recover(
    journal_path: &Path,
    journal: Ps2RestoreJournal,
    seconds: u64,
) -> Result<Ps2RecoveryOutcome, Ps2PsuRestoreError> {
    let phase = journal.phase;
    let mut record = Record {
        journal,
        path: journal_path,
        seconds,
    };
    let journal = &record.journal;
    let card = journal.card_path.clone();
    let here = is_exactly(&card, journal.post_identity, journal.post_sha256.as_deref());
    let absent = recovery_evidence::confirmed_absent(&card);
    let kept = |path: &Path| {
        Ps2RecoveryOutcome::NeedsAttention(format!(
            "{} could not be tidied away and is kept",
            path.display()
        ))
    };
    if phase == Ps2RestorePhase::UndoIntent {
        let aside = card
            .parent()
            .map(|folder| undo_temp_path(folder, &journal.operation_id))
            .ok_or_else(|| Ps2PsuRestoreError::InvalidPlan("card has no parent".into()))?;
        if here {
            record.say(
                Ps2RestorePhase::Published,
                "interrupted undo had not changed the card; undo is available again".into(),
            )?;
            return Ok(Ps2RecoveryOutcome::UndoNotApplied);
        }
        let was_moved = !recovery_evidence::confirmed_absent(&aside);
        if was_moved {
            // The exact file that was put there (`problem` checked it). It is
            // taken away only if its content is still in the backup, and
            // nothing has it open.
            let backed_up = read_source_card(&journal.psu_path)
                .is_ok_and(|bytes| Some(sha256_hex(&bytes)) == journal.post_sha256);
            if !backed_up {
                return Ok(kept(&aside));
            }
            let held = journal
                .post_identity
                .map(|identity| CardWriteLease::acquire(&aside, Some(identity)));
            if !matches!(held, Some(CardLeaseAttempt::Held(_))) {
                return Ok(kept(&aside));
            }
            clean_undo_temp(journal);
            if !recovery_evidence::confirmed_absent(&aside) {
                return Ok(kept(&aside));
            }
        }
        if was_moved || absent {
            record.say(Ps2RestorePhase::Undone, "undo had completed".into())?;
            return Ok(Ps2RecoveryOutcome::UndoCompleted);
        }
        let detail = "the card changed after an interrupted undo; it is kept as it is".to_string();
        record.say(Ps2RestorePhase::NeedsAttention, detail.clone())?;
        return Ok(Ps2RecoveryOutcome::NeedsAttention(detail));
    }
    if let Some(staged) = journal.staged_path.clone()
        && !recovery_evidence::confirmed_absent(&staged)
    {
        remove_owned_temp(journal);
        if !recovery_evidence::confirmed_absent(&staged) {
            return Ok(kept(&staged));
        }
    } else if here {
        let sound = inspect_memory_card(&card).map_err(Ps2PsuRestoreError::Io)?;
        if sound.health == MemoryCardHealth::Healthy {
            record.say(
                Ps2RestorePhase::Published,
                "the card was put there before the interruption and was verified on restart".into(),
            )?;
            return Ok(Ps2RecoveryOutcome::ConfirmedPublished);
        }
    }
    if phase == Ps2RestorePhase::Publishing
        && !absent
        && journal.post_identity.is_some_and(|ours| {
            fs::symlink_metadata(&card).is_ok_and(|now| now.ino() == ours.inode)
        })
    {
        let detail = "the new card changed after it was put there; it is kept as it is".to_string();
        record.say(Ps2RestorePhase::NeedsAttention, detail.clone())?;
        return Ok(Ps2RecoveryOutcome::NeedsAttention(detail));
    }
    record.say(
        Ps2RestorePhase::Abandoned,
        "interrupted before the card was put there".into(),
    )?;
    Ok(if phase == Ps2RestorePhase::Publishing {
        Ps2RecoveryOutcome::NotPublished
    } else {
        Ps2RecoveryOutcome::AbandonedBeforePublication
    })
}
