//! RetroArch playlists follow a game EmuWiz renamed or moved, and follow it
//! back when that is undone. The rewriting itself is
//! [`crate::retroarch_playlist_relink`] (JSON playlists only, a kept backup
//! beside each file, an atomic replace, nothing while RetroArch runs); this
//! module only decides which paths changed.
//!
//! Each change is recorded for History in a linked record keyed by the
//! History id ([`record_folder`]), with the backups, the entries changed,
//! the playlists not changed and why, for the rename and for its Undo.
//!
//! A playlist is never part of the game's change: a playlist that cannot be
//! updated is reported, and never stops, rolls back or blocks the game's own
//! rename, move or Undo.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::dat::rename_apply::model::{EntryState, RenameTransaction};
use crate::retroarch_playlist_relink::{
    RelinkReport, playlist_dirs, relink_playlists_with, retroarch_is_running,
};

/// Old path to new path for every entry this transaction moved: applied,
/// gone from its old path and present at its new one. An entry that left
/// its file where it was (a linked library builds a link to it) moved
/// nothing, so a playlist naming the old path is still right.
pub fn applied_moves(transaction: &RenameTransaction) -> BTreeMap<PathBuf, PathBuf> {
    transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::Applied)
        .filter(|entry| entry.source_path != entry.destination_path)
        .filter(|entry| is_back(&entry.source_path, &entry.destination_path))
        .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
        .collect()
}

/// New path to old path for every entry an Undo put back: applied (or left
/// by an earlier failed Undo) before this Undo, rolled back by it (the rollback engine checked the file is the one
/// that was moved), back at its old path and gone from the new one. Only
/// playlist items at exactly those new paths are pointed back, so an item
/// added or changed elsewhere is never clobbered.
pub fn undone_moves(
    before: &RenameTransaction,
    after: &RenameTransaction,
) -> BTreeMap<PathBuf, PathBuf> {
    let applied: BTreeMap<(&Path, &Path), ()> = before
        .entries
        .iter()
        .filter(|entry| undo_can_move_back(entry.state))
        .map(|entry| {
            (
                (
                    entry.source_path.as_path(),
                    entry.destination_path.as_path(),
                ),
                (),
            )
        })
        .collect();
    after
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::RolledBack)
        .filter(|entry| entry.source_path != entry.destination_path)
        .filter(|entry| {
            applied.contains_key(&(
                entry.source_path.as_path(),
                entry.destination_path.as_path(),
            ))
        })
        .filter(|entry| is_back(&entry.destination_path, &entry.source_path))
        .map(|entry| (entry.destination_path.clone(), entry.source_path.clone()))
        .collect()
}

/// Whether an entry in this state before the Undo may still be at its new
/// path, so that this Undo can be the one that put it back: applied, or an
/// earlier Undo that was interrupted or failed (for example on an occupied
/// path) and is retried now. Already rolled back, skipped or never applied
/// entries were not moved by this Undo.
fn undo_can_move_back(state: EntryState) -> bool {
    matches!(
        state,
        EntryState::Applied
            | EntryState::Applying
            | EntryState::RollingBack
            | EntryState::RollbackFailed
    )
}

/// The thing at `new` is gone and something is at `old` again.
pub fn is_back(new: &Path, old: &Path) -> bool {
    std::fs::symlink_metadata(new).is_err() && std::fs::symlink_metadata(old).is_ok()
}

/// Which list a recorded change was made to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Target {
    /// RetroArch playlists (records written before ES-DE support say nothing,
    /// which reads as this).
    #[default]
    RetroArch,
    /// ES-DE gamelists.
    EsDe,
    /// ES-DE's downloaded artwork (covers, screenshots, videos, ...):
    /// `rewritten` holds each file renamed (from, to).
    EsDeMedia,
    /// RomM: nothing is written; `romm` holds what RomM is predicted to do
    /// with each moved game's entry, for History to confirm after the next
    /// import of RomM's records.
    Romm,
}

/// Which way a playlist change went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FollowKind {
    /// Playlists followed a rename or move.
    Follow,
    /// Playlists followed an Undo back.
    Undo,
}

/// One playlist change, as recorded for History.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEvent {
    /// RetroArch playlists or ES-DE gamelists.
    #[serde(default)]
    pub target: Target,
    pub kind: FollowKind,
    pub at_unix: u64,
    /// The paths followed (from, to).
    pub moves: Vec<(PathBuf, PathBuf)>,
    /// Nothing was written: RetroArch (or, for gamelists, ES-DE) was open.
    pub retroarch_running: bool,
    /// Playlist entries re-pointed.
    pub items: usize,
    /// Each playlist rewritten, with the backup kept beside it.
    pub rewritten: Vec<(PathBuf, PathBuf)>,
    /// Each playlist not rewritten, with why.
    pub skipped: Vec<(PathBuf, String)>,
    /// Recorded before the change was made: `rewritten` lists what was about
    /// to be done. A planned event with no completed one after it means the
    /// change may have stopped part-way (each file is at one of its names).
    #[serde(default)]
    pub planned: bool,
    /// See [`RelinkReport::identities`].
    #[serde(default)]
    pub identities: Vec<(u64, u64, u64)>,
    /// See [`RelinkReport::moved_entries`].
    #[serde(default)]
    pub moved_entries: Vec<(PathBuf, String)>,
    /// RomM only: each moved game's predicted outcome.
    #[serde(default)]
    pub romm: Vec<crate::identity_source::romm::continuity::Prediction>,
}

/// Every playlist change made for one History entry (a rename or
/// organisation transaction, or a folder move), oldest first. A record of its
/// own beside the journals, linked by the History id: a sealed journal is
/// never changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistRecord {
    pub version: u32,
    pub history_id: String,
    pub events: Vec<PlaylistEvent>,
}

const RECORD_VERSION: u32 = 1;

/// Where the records for `journal_dir`'s History entries live: a folder
/// beside it (never inside it, so journal readers never see them).
pub fn record_folder(journal_dir: &Path) -> PathBuf {
    let name = journal_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "journal".into());
    journal_dir.with_file_name(format!("{name}-retroarch-playlists"))
}

fn record_path(folder: &Path, history_id: &str) -> Option<PathBuf> {
    let safe = !history_id.is_empty()
        && history_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    safe.then(|| folder.join(format!("{history_id}.json")))
}

/// The playlist record for `history_id`, if any playlist change was made.
pub fn load_record(folder: &Path, history_id: &str) -> Result<Option<PlaylistRecord>, String> {
    let Some(path) = record_path(folder, history_id) else {
        return Ok(None);
    };
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| format!("the playlist record could not be read: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("the playlist record could not be read: {error}")),
    }
}

fn append_event(folder: &Path, history_id: &str, event: &PlaylistEvent) -> Result<(), String> {
    let path =
        record_path(folder, history_id).ok_or("the History id is not usable as a record name")?;
    let mut record = load_record(folder, history_id)?.unwrap_or(PlaylistRecord {
        version: RECORD_VERSION,
        history_id: history_id.to_string(),
        events: Vec::new(),
    });
    record.events.push(event.clone());
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let text = serde_json::to_string_pretty(&record).map_err(|error| error.to_string())?;
    crate::atomic_write_text(&path, &text).map_err(|error| error.to_string())
}

/// Records one playlist change under every History id it belongs to. `None`
/// when recorded; otherwise why not, for the outcome message (a playlist
/// record never blocks the game's change).
pub fn record_event(
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    report: &RelinkReport,
) -> Option<String> {
    record_event_for(
        Target::RetroArch,
        journal_dir,
        history_ids,
        kind,
        moves,
        report,
    )
}

/// [`record_event`] for either target.
pub fn record_event_for(
    target: Target,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    report: &RelinkReport,
) -> Option<String> {
    if moves.is_empty() {
        return None;
    }
    let event = PlaylistEvent {
        target,
        kind,
        at_unix: crate::dat::sources::now_unix(),
        moves: moves
            .iter()
            .map(|(from, to)| (from.clone(), to.clone()))
            .collect(),
        retroarch_running: report.retroarch_running,
        items: report.items,
        rewritten: report.rewritten.clone(),
        skipped: report.skipped.clone(),
        planned: false,
        identities: report.identities.clone(),
        moved_entries: report.moved_entries.clone(),
        romm: Vec::new(),
    };
    let folder = record_folder(journal_dir);
    let failed: Vec<String> = history_ids
        .iter()
        .filter_map(|id| append_event(&folder, id, &event).err())
        .collect();
    (!failed.is_empty()).then(|| {
        format!(
            "The {} change could not be recorded in History ({}); the backups beside each file remain.",
            match target {
                Target::RetroArch => "RetroArch playlist",
                Target::EsDe => "ES-DE gamelist",
                Target::EsDeMedia => "ES-DE artwork",
                Target::Romm => "RomM prediction",
            },
            failed.join("; ")
        )
    })
}

/// Records, under each History id, what RomM is predicted to do with each
/// moved game's entry (read from `cache`, EmuWiz's last import of RomM's
/// records), and returns the preview-style lines. Nothing is sent to RomM.
pub fn record_romm_predictions(
    cache: &crate::identity_source::cache::IdentityCache,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::identity_source::romm::continuity;
    let predictions = continuity::predict(cache, moves);
    if predictions.is_empty() {
        return None;
    }
    let event = PlaylistEvent {
        target: Target::Romm,
        kind,
        at_unix: crate::dat::sources::now_unix(),
        moves: moves
            .iter()
            .map(|(from, to)| (from.clone(), to.clone()))
            .collect(),
        retroarch_running: false,
        items: 0,
        rewritten: Vec::new(),
        skipped: Vec::new(),
        planned: false,
        identities: Vec::new(),
        moved_entries: Vec::new(),
        romm: predictions.clone(),
    };
    let folder = record_folder(journal_dir);
    let failed: Vec<String> = history_ids
        .iter()
        .filter_map(|id| append_event(&folder, id, &event).err())
        .collect();
    let kept = predictions
        .iter()
        .filter(|p| p.outcome == continuity::Outcome::Continues)
        .count();
    let mut line = format!(
        "RomM (predicted, nothing sent to RomM): {kept} of {} entr{} kept at RomM's next scan; History confirms it after the next import of RomM's records.",
        predictions.len(),
        if predictions.len() == 1 { "y" } else { "ies" }
    );
    for prediction in predictions
        .iter()
        .filter(|p| p.outcome != continuity::Outcome::Continues)
    {
        line.push(' ');
        line.push_str(&continuity::prediction_line(prediction));
        line.push('.');
    }
    if !failed.is_empty() {
        line.push_str(&format!(
            " The prediction could not be recorded in History ({}).",
            failed.join("; ")
        ));
    }
    Some(line)
}

/// EmuWiz's last import of RomM's records, when there is a usable one.
pub fn romm_cache() -> Option<crate::identity_source::cache::IdentityCache> {
    use crate::identity_source::cache::{IdentityCacheLocation, load_cache};
    use crate::identity_source::model::IdentityProvider;
    let root = crate::identity_source::settings::default_identity_root().ok()?;
    load_cache(
        &IdentityCacheLocation::new(&root, IdentityProvider::Romm),
        None,
    )
    .ok()
}

/// Records, under each History id, the artwork renames about to be made,
/// before any is made. `None` when recorded; otherwise why not (then nothing
/// is renamed).
pub fn record_planned(
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    planned: &[(PathBuf, PathBuf)],
    identities: &[(u64, u64, u64)],
) -> Option<String> {
    let event = PlaylistEvent {
        target: Target::EsDeMedia,
        kind,
        at_unix: crate::dat::sources::now_unix(),
        moves: moves
            .iter()
            .map(|(from, to)| (from.clone(), to.clone()))
            .collect(),
        retroarch_running: false,
        items: 0,
        rewritten: planned.to_vec(),
        skipped: Vec::new(),
        planned: true,
        identities: identities.to_vec(),
        moved_entries: Vec::new(),
        romm: Vec::new(),
    };
    let folder = record_folder(journal_dir);
    let failed: Vec<String> = history_ids
        .iter()
        .filter_map(|id| append_event(&folder, id, &event).err())
        .collect();
    (!failed.is_empty()).then(|| failed.join("; "))
}

/// Follows `moves` in the playlists in `dirs`, records the outcome under each
/// History id, and returns the line for the outcome message.
pub fn follow_and_record(
    dirs: &[PathBuf],
    retroarch_running: bool,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    if moves.is_empty() {
        return None;
    }
    let report = relink_playlists_with(dirs, moves, retroarch_running);
    let lines: Vec<String> = summary_line(&report)
        .into_iter()
        .chain(record_event(journal_dir, history_ids, kind, moves, &report))
        .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// Follows `moves` in the ES-DE gamelists under `es_de_root` (paths relative
/// to `rom_roots`), records the outcome under each History id, and returns
/// the line for the outcome message.
pub fn follow_gamelists_and_record(
    es_de_root: &Path,
    rom_roots: &[PathBuf],
    es_de_running: bool,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::es_de_gamelist_relink as es_de;
    if moves.is_empty() || !es_de_root.join("gamelists").is_dir() {
        return None;
    }
    // An Undo moves an entry back to its old system only if it is still
    // exactly as it was written there.
    let expected = (kind == FollowKind::Undo).then(|| recorded_entries(journal_dir, history_ids));
    let report = es_de::relink_gamelists_checked(
        es_de_root,
        rom_roots,
        moves,
        es_de_running,
        expected.as_ref(),
    );
    let lines: Vec<String> = es_de::summary_line(&report)
        .into_iter()
        .chain(record_event_for(
            Target::EsDe,
            journal_dir,
            history_ids,
            kind,
            moves,
            &report,
        ))
        .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// Renames ES-DE's artwork under `media_root` to follow `moves` (games in
/// `rom_roots`), recording the planned renames under each History id before
/// any is made and the outcome after. Returns the line for the outcome
/// message. Nothing is renamed while ES-DE may be open, or when the plan
/// could not be recorded first.
#[allow(clippy::too_many_arguments)]
pub fn follow_media_and_record(
    media_root: &Path,
    gamelists: &Path,
    rom_roots: &[PathBuf],
    es_de_running: bool,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::es_de_media_follow as media;
    if moves.is_empty() || !media_root.is_dir() {
        return None;
    }
    // An Undo moves back only the renames recorded for these History
    // entries, each only if it is still the same file; it never plans
    // from names.
    let plan = match kind {
        FollowKind::Follow => media::plan(media_root, gamelists, rom_roots, moves),
        FollowKind::Undo => media::undo_plan(&recorded_artwork(journal_dir, history_ids)),
    };
    if plan.renames.is_empty() && plan.refused.is_empty() {
        return None;
    }
    let report = if es_de_running {
        RelinkReport {
            retroarch_running: true,
            ..RelinkReport::default()
        }
    } else if plan.renames.is_empty() {
        media::apply(&plan)
    } else if let Some(why) = record_planned(
        journal_dir,
        history_ids,
        kind,
        moves,
        &plan.renames,
        &plan.identities,
    ) {
        return Some(format!(
            "ES-DE artwork was not renamed, because the change could not be recorded in History first ({why}); it keeps the previous name."
        ));
    } else {
        media::apply(&plan)
    };
    let lines: Vec<String> = media::summary_line(&report)
        .into_iter()
        .chain(record_event_for(
            Target::EsDeMedia,
            journal_dir,
            history_ids,
            kind,
            moves,
            &report,
        ))
        .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// Every artwork rename recorded for `history_ids` (planned or made, with
/// the file's identity), newest first, once each.
fn recorded_artwork(
    journal_dir: &Path,
    history_ids: &[&str],
) -> Vec<(PathBuf, PathBuf, (u64, u64, u64))> {
    let folder = record_folder(journal_dir);
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for id in history_ids {
        let Ok(Some(record)) = load_record(&folder, id) else {
            continue;
        };
        for event in record.events.iter().rev() {
            if event.target != Target::EsDeMedia || event.kind != FollowKind::Follow {
                continue;
            }
            for (at, (from, to)) in event.rewritten.iter().enumerate() {
                let Some(identity) = event.identities.get(at).copied() else {
                    continue;
                };
                if seen.insert((from.clone(), to.clone())) {
                    out.push((from.clone(), to.clone(), identity));
                }
            }
        }
    }
    out
}

/// Every gamelist entry recorded as moved to another system for
/// `history_ids`, by the game's new path, exactly as it was written.
fn recorded_entries(journal_dir: &Path, history_ids: &[&str]) -> BTreeMap<PathBuf, String> {
    let folder = record_folder(journal_dir);
    let mut out = BTreeMap::new();
    for id in history_ids {
        let Ok(Some(record)) = load_record(&folder, id) else {
            continue;
        };
        for event in &record.events {
            if event.target == Target::EsDe && event.kind == FollowKind::Follow {
                for (path, element) in &event.moved_entries {
                    out.insert(path.clone(), element.clone());
                }
            }
        }
    }
    out
}

/// [`follow_and_record`] and [`follow_gamelists_and_record`] for the
/// person's own RetroArch (native and Flatpak playlists under `home`) and
/// ES-DE (`~/ES-DE`). `home` is `None` in tests, which never reach the
/// person's own playlists or gamelists.
pub fn follow_in_home(
    home: Option<&Path>,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::es_de_gamelist_relink as es_de;
    let home = home?;
    if moves.is_empty() {
        return None;
    }
    let es_de_root = es_de::es_de_root(home);
    let lines: Vec<String> =
        follow_and_record(
            &playlist_dirs(home),
            retroarch_is_running(),
            journal_dir,
            history_ids,
            kind,
            moves,
        )
        .into_iter()
        .chain(
            es_de_root
                .join("gamelists")
                .is_dir()
                .then(|| {
                    follow_gamelists_and_record(
                        &es_de_root,
                        &es_de::rom_roots(home),
                        es_de::es_de_may_be_running(),
                        journal_dir,
                        history_ids,
                        kind,
                        moves,
                    )
                })
                .flatten(),
        )
        .chain(follow_media_and_record(
            &crate::es_de_media_follow::media_root(home),
            &es_de_root.join("gamelists"),
            &es_de::rom_roots(home),
            es_de::es_de_may_be_running(),
            journal_dir,
            history_ids,
            kind,
            moves,
        ))
        .chain(romm_cache().and_then(|cache| {
            record_romm_predictions(&cache, journal_dir, history_ids, kind, moves)
        }))
        .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// The person's home folder for [`follow_in_home`]; `None` when unknown.
pub fn home_folder() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// One line for an outcome message, or `None` when no playlist was involved.
pub fn summary_line(report: &RelinkReport) -> Option<String> {
    if report.retroarch_running {
        return Some(
            "RetroArch is open, so its playlists were not updated: they still list the previous file name."
                .into(),
        );
    }
    let mut parts = Vec::new();
    if report.items > 0 {
        parts.push(format!(
            "{} RetroArch playlist entr{} updated in {} playlist{} (a backup of each is kept beside it)",
            report.items,
            if report.items == 1 { "y" } else { "ies" },
            report.rewritten.len(),
            if report.rewritten.len() == 1 { "" } else { "s" },
        ));
    }
    if !report.skipped.is_empty() {
        parts.push(format!(
            "{} RetroArch playlist{} not updated: {}",
            report.skipped.len(),
            if report.skipped.len() == 1 { "" } else { "s" },
            report
                .skipped
                .iter()
                .map(|(file, why)| format!("{} ({why})", file.display()))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    (!parts.is_empty()).then(|| format!("{}.", parts.join(". ")))
}

// Tested end to end with real renames in `game_rename_tests.rs`.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::rename_apply::model::{
        ObjectIdentity, ObjectKind, TransactionEntry, TransactionOperation, TransactionState,
    };

    fn entry(from: &Path, to: &Path, state: EntryState) -> TransactionEntry {
        TransactionEntry {
            source_path: from.to_path_buf(),
            destination_path: to.to_path_buf(),
            original_basename: "a".into(),
            proposed_basename: "b".into(),
            identity: ObjectIdentity {
                size_bytes: 1,
                modified_unix: 0,
                kind: ObjectKind::RegularFile,
                ino: 1,
                dev: 1,
                freshness: None,
            },
            operation: TransactionOperation::RenameMove,
            preflight_passed: true,
            preflight_failures: Vec::new(),
            state,
            failure_reason: None,
            applied_at_unix: None,
            rolled_back_at_unix: None,
            unknown: Default::default(),
        }
    }

    fn transaction(entries: Vec<TransactionEntry>) -> RenameTransaction {
        RenameTransaction {
            transaction_id: "t".into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: 0,
            source_scan_root: String::new(),
            state: TransactionState::Applied,
            entries,
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        }
    }

    /// Codex P2 on #669: an Undo that first failed (the old path was
    /// occupied) and then succeeded on retry still points playlists back.
    /// An entry already rolled back before this Undo, or never applied, is
    /// not this Undo's to follow.
    #[test]
    fn a_retried_undo_after_a_failed_one_points_playlists_back() {
        let temp = tempfile::tempdir().unwrap();
        let path = |name: &str| temp.path().join(name);
        for name in ["retried-old", "earlier-old", "skipped-old"] {
            std::fs::write(path(name), b"x").unwrap();
        }
        let before = transaction(vec![
            entry(
                &path("retried-old"),
                &path("retried-new"),
                EntryState::RollbackFailed,
            ),
            entry(
                &path("earlier-old"),
                &path("earlier-new"),
                EntryState::RolledBack,
            ),
            entry(
                &path("skipped-old"),
                &path("skipped-new"),
                EntryState::Skipped,
            ),
        ]);
        let after = transaction(vec![
            entry(
                &path("retried-old"),
                &path("retried-new"),
                EntryState::RolledBack,
            ),
            entry(
                &path("earlier-old"),
                &path("earlier-new"),
                EntryState::RolledBack,
            ),
            entry(
                &path("skipped-old"),
                &path("skipped-new"),
                EntryState::RolledBack,
            ),
        ]);
        let back = undone_moves(&before, &after);
        assert_eq!(
            back,
            BTreeMap::from([(path("retried-new"), path("retried-old"))])
        );
    }
}
