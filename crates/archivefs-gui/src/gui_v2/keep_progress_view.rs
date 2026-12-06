//! Blue: saves a PCSX2 Cheat Finder session with Keep Progress left waiting
//! for the player's decision. Drawn by the Save Manager (where a deferred
//! recovery stays, across restarts) and by the PCSX2 Cheat Finder page when
//! a session ends. Everything it asks for is done by the core's keep-saves
//! functions (`cheat_finder::pine::keep`): each chosen save is merged into
//! the card as it is now, the card backed up and verified first, with Undo
//! under the Save Manager's "Card changes".

use crate::ui::components::{ActionStyle, StatusTone, action_button, card, status_badge};
use archivefs_core::cheat_finder::pine::keep::{
    Listed, Recoverable, UndoAvailability, UndoRecord, UndoSave, UndoState,
};
use eframe::egui;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// One waiting recovery, with what replacing the whole card would take off
/// the card now.
#[derive(Debug, Clone)]
pub(crate) struct RecoveryRow {
    pub listed: Listed,
    pub losses: Result<Vec<String>, String>,
    /// What Discard would remove (the copy and its size), or why the copy
    /// stays; the outer error: it could not be worked out.
    pub discard_removes: Result<Result<(PathBuf, u64), String>, String>,
}

/// The state of one merge Keep Progress made, for Undo of single saves.
pub(crate) type UndoStatus =
    Result<(UndoRecord, Vec<(UndoSave, UndoState)>, UndoAvailability), String>;

/// One merge Keep Progress made that still has a save to show.
#[derive(Debug, Clone)]
pub(crate) struct KeptRow {
    pub record: PathBuf,
    pub status: UndoStatus,
}

/// What the player has ticked to undo in one merge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UndoChoice {
    pub selected: BTreeSet<String>,
    /// Saves changed since that the player chose to undo anyway.
    pub even_if_changed: BTreeSet<String>,
}

/// What the player has ticked so far for one recovery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RecoveryChoice {
    pub selected: BTreeSet<String>,
    pub confirm_discard: bool,
    pub whole_card_understood: bool,
}

/// What the player asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RecoveryAction {
    /// Merge these saves; `session_copy` are those that changed on the card
    /// too, for which the player chose the session's copy.
    Keep {
        record: PathBuf,
        names: Vec<String>,
        session_copy: Vec<String>,
    },
    Discard(PathBuf),
    WholeCard {
        record: PathBuf,
        losses: Vec<String>,
    },
    /// Undo these saves of one merge; `even_if_changed`: those changed
    /// since, which the player chose to undo anyway.
    UndoSaves {
        record: PathBuf,
        names: Vec<String>,
        even_if_changed: Vec<String>,
    },
}

/// The saves "Select all" picks: those not already on the card and not
/// changed on the card too (a conflict is always the player's own choice).
pub(crate) fn appropriate(saves: &[Recoverable]) -> BTreeSet<String> {
    saves
        .iter()
        .filter(|s| !s.already_there && !s.conflict)
        .map(|s| s.save.name.clone())
        .collect()
}

/// The Keep request for what is ticked; ticking a conflicting save means
/// choosing the session's copy of it.
pub(crate) fn keep_request(
    record: &Path,
    saves: &[Recoverable],
    choice: &RecoveryChoice,
) -> Option<RecoveryAction> {
    let chosen: Vec<&Recoverable> = saves
        .iter()
        .filter(|s| !s.already_there && choice.selected.contains(&s.save.name))
        .collect();
    if chosen.is_empty() {
        return None;
    }
    Some(RecoveryAction::Keep {
        record: record.to_path_buf(),
        names: chosen.iter().map(|s| s.save.name.clone()).collect(),
        session_copy: chosen
            .iter()
            .filter(|s| s.conflict)
            .map(|s| s.save.name.clone())
            .collect(),
    })
}

fn save_line(
    ui: &mut egui::Ui,
    save: &Recoverable,
    serial: &str,
    choice: &mut RecoveryChoice,
    idle: bool,
) {
    let s = &save.save;
    ui.horizontal_wrapped(|ui| {
        if save.already_there {
            status_badge(ui, "Already on your card", StatusTone::Success);
        } else {
            let mut on = choice.selected.contains(&s.name);
            let label = if save.conflict {
                "Use the session's copy"
            } else {
                "Keep"
            };
            if ui
                .add_enabled(idle, egui::Checkbox::new(&mut on, label))
                .changed()
            {
                if on {
                    choice.selected.insert(s.name.clone());
                } else {
                    choice.selected.remove(&s.name);
                }
            }
        }
        ui.strong(s.title.as_deref().unwrap_or(&s.name));
        if s.title.is_some() {
            ui.label(&s.name);
        }
        match (&s.product_code, s.this_game) {
            (_, true) => status_badge(ui, format!("{serial} (this game)"), StatusTone::Info),
            (Some(code), false) => {
                status_badge(ui, format!("{code}, not {serial}"), StatusTone::Pending)
            }
            (None, false) => status_badge(ui, "No product code", StatusTone::Pending),
        }
        ui.label(if s.new {
            "new in the session"
        } else {
            "changed in the session"
        });
        if let Some(when) = &s.modified {
            ui.label(format!("saved {when}"));
        }
    });
    if save.conflict && !save.already_there {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "This save also changed on your card since the session began. Leave it unticked to \
             keep your card's copy; tick it to replace your card's copy with the session's (your \
             card's copy stays in the backup made first).",
        );
    }
}

/// What the player can do about a recovery that cannot be shown.
pub(crate) const UNREADABLE_RECOVERY_NEXT: &str = "The session's memory card is still kept, and \
    EmuWiz will not remove it by itself. If your own card is missing or damaged, you can put the \
    whole session card in its place with “Restore to…” in the memory card backups below. Once your card can be \
    read again, the saves are offered here one by one.";

/// Draws one recovery. Returns what the player asked for, if anything.
pub(crate) fn recovery_card(
    ui: &mut egui::Ui,
    row: &RecoveryRow,
    choice: &mut RecoveryChoice,
    idle: bool,
) -> Option<RecoveryAction> {
    let record = &row.listed.record;
    let mut asked = None;
    card(ui, |ui| {
        ui.set_width(ui.available_width());
        let (recovery, saves) = match &row.listed.state {
            Ok(state) => state,
            Err(why) => {
                ui.strong("Saves from a Cheat Finder session");
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("This recovery cannot be read: {why}. Nothing was changed."),
                )
                .on_hover_text(record.display().to_string());
                ui.label(UNREADABLE_RECOVERY_NEXT);
                // Only a record that can be read can be closed.
                if row.discard_removes.is_ok() {
                    if action_button(ui, "Discard…", ActionStyle::Destructive, idle).clicked() {
                        choice.confirm_discard = true;
                    }
                    if choice.confirm_discard {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(format!(
                                "Stop offering these saves? Your card is not changed. {}",
                                discard_words(&row.discard_removes)
                            ));
                            if action_button(ui, "Discard", ActionStyle::Destructive, idle)
                                .clicked()
                            {
                                asked = Some(RecoveryAction::Discard(record.clone()));
                                choice.confirm_discard = false;
                            }
                            if action_button(ui, "Cancel", ActionStyle::Quiet, true).clicked() {
                                choice.confirm_discard = false;
                            }
                        });
                    }
                }
                return;
            }
        };
        ui.strong(format!(
            "Saves from a Cheat Finder session ({}) waiting for your decision",
            recovery.serial
        ));
        ui.label(format!("Memory card: {}", recovery.card.display()));
        if !recovery.kept_automatically.is_empty() {
            ui.label(format!(
                "Kept automatically when the session ended: {}.",
                recovery.kept_automatically.join(", ")
            ));
        }
        ui.label(
            "These were not merged by themselves. Each save you keep is merged into your card as \
             it is now; the card is backed up and checked first, nothing else on it changes, and \
             each kept save can be undone on its own below.",
        );
        ui.add_space(4.0);
        for save in saves {
            save_line(ui, save, &recovery.serial, choice, idle);
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let all = appropriate(saves);
            if action_button(
                ui,
                "Select all",
                ActionStyle::Secondary,
                idle && !all.is_empty(),
            )
            .on_hover_text("Every save not already on your card and not changed on it too")
            .clicked()
            {
                choice.selected.extend(all);
            }
            let request = keep_request(record, saves, choice);
            if action_button(
                ui,
                "Keep selected",
                ActionStyle::Primary,
                idle && request.is_some(),
            )
            .clicked()
            {
                asked = request;
            }
            if action_button(ui, "Decide later", ActionStyle::Quiet, true)
                .on_hover_text("Nothing changes; these saves stay here in the Save Manager")
                .clicked()
            {
                *choice = RecoveryChoice::default();
            }
            if action_button(ui, "Discard…", ActionStyle::Destructive, idle).clicked() {
                choice.confirm_discard = true;
            }
        });
        if choice.confirm_discard {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "Stop offering these saves? Your card is not changed. {}",
                    discard_words(&row.discard_removes)
                ));
                if action_button(ui, "Discard", ActionStyle::Destructive, idle).clicked() {
                    asked = Some(RecoveryAction::Discard(record.clone()));
                    choice.confirm_discard = false;
                }
                if action_button(ui, "Cancel", ActionStyle::Quiet, true).clicked() {
                    choice.confirm_discard = false;
                }
            });
        }
        ui.collapsing("Advanced: replace the whole card", |ui| {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "This replaces your ENTIRE memory card with the card as the session left it. \
                 Keeping single saves above keeps everything else and is almost always the right \
                 choice.",
            );
            match &row.losses {
                Err(why) => {
                    ui.label(format!("Not available now: {why}"));
                }
                Ok(losses) => {
                    if losses.is_empty() {
                        ui.label("No save on your card now would be lost.");
                    } else {
                        ui.label(format!(
                            "These saves on your card now would be taken off it (kept only in the \
                             backup made first): {}.",
                            losses.join(", ")
                        ));
                    }
                    ui.add_enabled(
                        idle,
                        egui::Checkbox::new(
                            &mut choice.whole_card_understood,
                            "I understand the whole card is replaced",
                        ),
                    );
                    if action_button(
                        ui,
                        "Replace the whole card",
                        ActionStyle::Destructive,
                        idle && choice.whole_card_understood,
                    )
                    .clicked()
                    {
                        asked = Some(RecoveryAction::WholeCard {
                            record: record.clone(),
                            losses: losses.clone(),
                        });
                        choice.whole_card_understood = false;
                    }
                }
            }
        });
    });
    asked
}

/// What Discard removes, in the player's words.
pub(crate) fn discard_words(removes: &Result<Result<(PathBuf, u64), String>, String>) -> String {
    match removes {
        Ok(Ok((copy, bytes))) => format!(
            "The session's card copy ({}, {:.1} MB) is deleted for good.",
            copy.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            *bytes as f64 / 1_048_576.0
        ),
        Ok(Err(why)) => format!("Nothing is deleted: the session's card copy {why}."),
        Err(why) => format!("Nothing is deleted ({why})."),
    }
}

/// The request for what is ticked in one merge; a save changed since is
/// asked for only when the player also chose “even if changed”.
pub(crate) fn undo_request(
    record: &Path,
    states: &[(UndoSave, UndoState)],
    choice: &UndoChoice,
) -> Option<RecoveryAction> {
    let names: Vec<String> = states
        .iter()
        .filter(|(save, state)| {
            choice.selected.contains(&save.name)
                && match state {
                    UndoState::Available => true,
                    UndoState::ChangedSince => choice.even_if_changed.contains(&save.name),
                    _ => false,
                }
        })
        .map(|(save, _)| save.name.clone())
        .collect();
    if names.is_empty() {
        return None;
    }
    let even_if_changed = states
        .iter()
        .filter(|(save, state)| *state == UndoState::ChangedSince && names.contains(&save.name))
        .map(|(save, _)| save.name.clone())
        .collect();
    Some(RecoveryAction::UndoSaves {
        record: record.to_path_buf(),
        names,
        even_if_changed,
    })
}

/// How one merge's Undo stands, in words, with its tone.
pub(crate) fn availability_words(
    whole: UndoAvailability,
) -> (&'static str, StatusTone, &'static str) {
    match whole {
        UndoAvailability::Available => (
            "Undo available",
            StatusTone::Success,
            "Every save this kept is still as it was kept; undoing it leaves everything else on \
             the card as it is now.",
        ),
        UndoAvailability::Partly => (
            "Undo available with a warning",
            StatusTone::Warning,
            "A save changed on the card since it was kept. Its earlier version is still kept and \
             can be put back, but that replaces the newer progress in that save; the card as it \
             is now is backed up and checked first.",
        ),
        UndoAvailability::Unavailable => (
            "Undo not available",
            StatusTone::Pending,
            "Nothing from this can be undone: its saves are undone or gone from the card, or the \
             card as it was before is no longer kept.",
        ),
    }
}

/// Draws one merge Keep Progress made, with Undo of single saves. Buttons
/// appear only for what can succeed.
pub(crate) fn kept_card(
    ui: &mut egui::Ui,
    row: &KeptRow,
    choice: &mut UndoChoice,
    idle: bool,
) -> Option<RecoveryAction> {
    let mut asked = None;
    card(ui, |ui| {
        ui.set_width(ui.available_width());
        let (undo, states, whole) = match &row.status {
            Ok(status) => status,
            Err(why) => {
                ui.strong("Saves kept by a Cheat Finder session");
                ui.label(format!(
                    "Undo not available: this cannot be read ({why}). Nothing was changed."
                ))
                .on_hover_text(row.record.display().to_string());
                return;
            }
        };
        let (badge, tone, words) = availability_words(*whole);
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("Saves kept on {}", undo.card.display()));
            status_badge(ui, badge, tone);
        });
        ui.label(words);
        for (save, state) in states {
            ui.horizontal_wrapped(|ui| {
                match state {
                    UndoState::Available | UndoState::ChangedSince => {
                        let mut on = choice.selected.contains(&save.name);
                        if ui
                            .add_enabled(idle, egui::Checkbox::new(&mut on, "Undo"))
                            .changed()
                        {
                            if on {
                                choice.selected.insert(save.name.clone());
                            } else {
                                choice.selected.remove(&save.name);
                                choice.even_if_changed.remove(&save.name);
                            }
                        }
                    }
                    _ => {}
                }
                ui.strong(&save.name);
                ui.label(if save.before.is_some() {
                    "replaced an older copy"
                } else {
                    "new on the card"
                });
                ui.label(state.words());
            });
            if *state == UndoState::ChangedSince && choice.selected.contains(&save.name) {
                let mut anyway = choice.even_if_changed.contains(&save.name);
                if ui
                    .add_enabled(
                        idle,
                        egui::Checkbox::new(
                            &mut anyway,
                            "Replace the newer progress in this save with the earlier version (a safety \
                             copy of the card as it is now is made first)",
                        ),
                    )
                    .changed()
                {
                    if anyway {
                        choice.even_if_changed.insert(save.name.clone());
                    } else {
                        choice.even_if_changed.remove(&save.name);
                    }
                }
            }
        }
        let request = undo_request(&row.record, states, choice);
        if states
            .iter()
            .any(|(_, s)| matches!(s, UndoState::Available | UndoState::ChangedSince))
            && action_button(
                ui,
                "Undo selected",
                ActionStyle::Undo,
                idle && request.is_some(),
            )
            .on_hover_text("Every other save on the card stays exactly as it is now")
            .clicked()
        {
            asked = request;
        }
    });
    asked
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::cheat_finder::pine::keep::ChangedSave;

    fn save(name: &str, conflict: bool, already_there: bool) -> Recoverable {
        Recoverable {
            save: ChangedSave {
                name: name.into(),
                new: true,
                product_code: None,
                title: None,
                this_game: false,
                fingerprint: String::new(),
                modified: None,
            },
            conflict,
            already_there,
        }
    }

    #[test]
    fn a_save_changed_since_is_undone_only_when_also_chosen_anyway() {
        let record = PathBuf::from("/r/undo/1.json");
        let save = |name: &str| UndoSave {
            name: name.into(),
            before: None,
            after: String::new(),
        };
        let states = [
            (save("A"), UndoState::Available),
            (save("B"), UndoState::ChangedSince),
            (save("C"), UndoState::Gone),
        ];
        let mut choice = UndoChoice::default();
        choice
            .selected
            .extend(["A".to_string(), "B".to_string(), "C".to_string()]);
        assert_eq!(
            undo_request(&record, &states, &choice),
            Some(RecoveryAction::UndoSaves {
                record: record.clone(),
                names: vec!["A".into()],
                even_if_changed: vec![],
            })
        );
        choice.even_if_changed.insert("B".into());
        assert_eq!(
            undo_request(&record, &states, &choice),
            Some(RecoveryAction::UndoSaves {
                record,
                names: vec!["A".into(), "B".into()],
                even_if_changed: vec!["B".into()],
            })
        );
    }

    #[test]
    fn discard_says_exactly_what_it_deletes() {
        let gone = discard_words(&Ok(Ok((PathBuf::from("/b/Mcd001-1.ps2"), 8_650_752))));
        assert!(
            gone.contains("Mcd001-1.ps2") && gone.contains("8.2 MB") && gone.contains("deleted")
        );
        let kept = discard_words(&Ok(Err("it stays: needed for Undo".into())));
        assert!(kept.starts_with("Nothing is deleted"));
    }

    #[test]
    fn select_all_never_takes_a_conflict_or_a_save_already_there() {
        let saves = [
            save("A", false, false),
            save("B", true, false),
            save("C", false, true),
        ];
        assert_eq!(appropriate(&saves), BTreeSet::from(["A".to_string()]));
    }

    #[test]
    fn a_ticked_conflict_is_asked_for_as_the_sessions_copy() {
        let record = PathBuf::from("/r/1.json");
        let saves = [
            save("A", false, false),
            save("B", true, false),
            save("C", false, true),
        ];
        let mut choice = RecoveryChoice::default();
        assert_eq!(keep_request(&record, &saves, &choice), None);
        choice
            .selected
            .extend(["A".to_string(), "B".to_string(), "C".to_string()]);
        assert_eq!(
            keep_request(&record, &saves, &choice),
            Some(RecoveryAction::Keep {
                record,
                names: vec!["A".into(), "B".into()],
                session_copy: vec!["B".into()],
            })
        );
    }
}
