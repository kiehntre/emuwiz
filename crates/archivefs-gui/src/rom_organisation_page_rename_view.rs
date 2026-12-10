//! A read-only view of the verified Rename preview for the one "Rename Games"
//! page (`gui_v2::rename_games`). It only reads the existing plan, approvals
//! and Undo handle and flips the existing approval and confirmation state;
//! planning, Apply and Undo stay the engine's (`generate_plan_reporting`,
//! `apply_cancellable`, `rollback`) and run on the shared worker.
use std::path::Path;

use archivefs_core::dat::rom_organisation::OrganisationStatus;

use super::RomOrganisationPageState;
use super::scope::RenameGroup;

/// One preview row as the Rename Games page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // the one Rename Games page no longer lists engine rows
pub(crate) struct RenameRow {
    pub source: String,
    pub current: String,
    pub proposed: String,
    pub group: RenameGroup,
    /// One line saying why the row cannot be renamed yet; `None` when ready.
    pub reason: Option<String>,
    /// Only a verified (Ready) row can be ticked.
    pub selectable: bool,
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn reason_for(group: RenameGroup, detail: Option<&str>) -> Option<String> {
    let base = match group {
        RenameGroup::Ready | RenameGroup::AlreadyCorrect => return None,
        RenameGroup::NeedsVerification => {
            "Not checked against a catalogue yet, so no verified name is known."
        }
        RenameGroup::NoCatalogueMatch => "No reliable catalogue match for this file.",
        RenameGroup::Conflict => "Another file already has the new name.",
        RenameGroup::Blocked => "A safety check stopped this file.",
    };
    Some(match detail {
        Some(detail) if matches!(group, RenameGroup::Conflict | RenameGroup::Blocked) => {
            format!("{base} {detail}")
        }
        _ => base.to_string(),
    })
}

#[allow(dead_code)] // engine rows are no longer listed on the one Rename Games page
impl RomOrganisationPageState {
    /// Identifies the plan the rows were built from.
    pub(crate) fn rename_plan_key(&self) -> Option<(u64, u64, usize)> {
        self.plan
            .as_ref()
            .map(|plan| (self.plan_generation, plan.generation, plan.entries.len()))
    }

    /// Every previewed row, in plan order. Display only.
    pub(crate) fn rename_rows(&self) -> Vec<RenameRow> {
        let Some(plan) = &self.plan else {
            return Vec::new();
        };
        plan.entries
            .iter()
            .map(|entry| {
                let group = self.group_of(entry);
                let arcade = entry.platform_display_name.eq_ignore_ascii_case("Arcade");
                let reason = if arcade && group == RenameGroup::Ready {
                    Some("Arcade sets are checked in the MAME tools.".to_string())
                } else {
                    reason_for(group, entry.reason.as_deref())
                };
                RenameRow {
                    source: entry.source_path.to_string_lossy().into_owned(),
                    current: file_name(&entry.source_path),
                    proposed: file_name(&entry.destination_path),
                    group,
                    reason,
                    selectable: group == RenameGroup::Ready
                        && entry.status == OrganisationStatus::Suggested
                        && !arcade,
                }
            })
            .collect()
    }

    pub(crate) fn rename_is_selected(&self, source: &str) -> bool {
        self.approved.contains(source)
    }

    pub(crate) fn rename_selected_count(&self) -> usize {
        self.approved.len()
    }

    /// Ticks or unticks a verified row (and its disc set, as the engine does).
    /// Rows that are not verified can never be ticked.
    pub(crate) fn rename_set_selected(&mut self, source: &str, on: bool) {
        if self.rename_set_selected_unsaved(source, on) {
            self.persist_approved_set();
        }
    }

    /// As `rename_set_selected` without writing the approvals file; true when
    /// the selection changed.
    fn rename_set_selected_unsaved(&mut self, source: &str, on: bool) -> bool {
        let selectable = self.plan.as_ref().is_some_and(|plan| {
            plan.entries.iter().any(|entry| {
                entry.source_path.to_string_lossy() == source
                    && entry.status == OrganisationStatus::Suggested
            })
        });
        if selectable && self.approved.contains(source) != on {
            self.toggle_approved_unsaved(source);
            return true;
        }
        false
    }

    /// Tick or untick every verified row at once.
    pub(crate) fn rename_select_all(&mut self, on: bool) {
        let sources: Vec<String> = self
            .rename_rows()
            .into_iter()
            .filter(|row| row.selectable)
            .map(|row| row.source)
            .collect();
        // One write of the approvals file for the whole change.
        let mut changed = false;
        for source in sources {
            changed |= self.rename_set_selected_unsaved(&source, on);
        }
        if changed {
            self.persist_approved_set();
        }
    }

    /// Asks to apply the ticked rows: opens the existing confirmation. Arcade
    /// rows never stay ticked. Nothing is written until the confirm button.
    pub(crate) fn rename_request_apply(&mut self) {
        self.restrict_quick_rename_approvals();
        self.pending_apply = Some(self.approved.len());
        self.pending_undo = false;
        self.confirm_text.clear();
    }

    pub(crate) fn rename_pending_apply(&self) -> Option<usize> {
        self.pending_apply
    }

    pub(crate) fn rename_cancel_apply(&mut self) {
        self.pending_apply = None;
        self.confirm_text.clear();
    }

    /// The phrase to type for a large batch, or `None` for a small one.
    pub(crate) fn rename_confirm_phrase(&self, count: usize) -> Option<String> {
        (count >= super::TYPED_CONFIRMATION_THRESHOLD)
            .then(|| super::apply_confirmation_phrase(self.mode, count))
    }

    pub(crate) fn rename_confirm_text_mut(&mut self) -> &mut String {
        &mut self.confirm_text
    }

    /// Whether the typed phrase (if one is needed) is right and Apply is safe
    /// to offer: the same gates as the Organise page's confirm button.
    pub(crate) fn rename_may_confirm(&self, count: usize) -> bool {
        let phrase_ok = self
            .rename_confirm_phrase(count)
            .is_none_or(|phrase| self.confirm_text.trim() == phrase);
        phrase_ok && super::older_writer_notice().is_none() && self.sources_complete()
    }

    /// The preview could not cover every file, so Apply stays off.
    pub(crate) fn rename_preview_incomplete(&self) -> bool {
        !self.sources_complete()
    }

    /// Undo is offered only for a held, verified-available Undo handle: the
    /// same conditions as the Organise page's Undo button.
    pub(crate) fn rename_undo_offered(&self) -> bool {
        self.applied.as_ref().is_some_and(|transaction| {
            archivefs_core::dat::rom_organisation::undo_blocker(transaction).is_none()
        }) && self.undo_not_ready.is_none()
            && !self.advanced_r2_selected
            && older_writer_none()
    }

    /// Why an Undo handle is held but cannot run, if so.
    pub(crate) fn rename_undo_problem(&self) -> Option<String> {
        let transaction = self.applied.as_ref()?;
        archivefs_core::dat::rom_organisation::undo_blocker(transaction)
            .or_else(|| self.undo_not_ready.clone())
    }

    /// The preview is held (it has been made).
    pub(crate) fn rename_has_plan(&self) -> bool {
        self.plan.is_some()
    }

    /// Test seam: a finished Apply whose Undo handle this page holds.
    #[cfg(test)]
    pub(crate) fn hold_applied_for_test(
        &mut self,
        transaction: archivefs_core::dat::rename_apply::RenameTransaction,
        message: &str,
    ) {
        self.applied = Some(transaction);
        self.result_message = Some(message.to_string());
        self.result_complete = true;
        self.plan = None;
        self.approved.clear();
    }

    /// Test seam: a preview of these rows, all verified rows ticked.
    #[cfg(test)]
    pub(crate) fn set_plan_for_test(
        &mut self,
        entries: Vec<archivefs_core::dat::rom_organisation::OrganisationPlanEntry>,
    ) {
        use archivefs_core::dat::rom_organisation::OrganisationPlan;
        let plan = OrganisationPlan {
            master_root: std::path::PathBuf::from("/nonexistent-rename-games-test"),
            mode: self.mode,
            content_policy: Default::default(),
            classifier_version: "test".into(),
            generation: 3,
            entries,
        };
        self.approved = plan
            .suggested()
            .map(|entry| entry.source_path.to_string_lossy().into_owned())
            .collect();
        self.plan = Some(plan);
        self.sources_scanned = true;
    }
}

fn older_writer_none() -> bool {
    super::older_writer_notice().is_none()
}
