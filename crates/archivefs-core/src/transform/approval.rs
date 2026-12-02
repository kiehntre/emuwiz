//! A person's approval of one exact transformation of their real library.
//!
//! This is the production authorisation model (owner directive 2026-12-01).
//! An approval covers one plan and nothing else:
//!
//! - it names the plan's SHA-256 digest, which the person saw in the preview
//!   (every path, effect, retained original, filesystem and step is inside
//!   that digest), so a plan that differs in any byte is refused;
//! - it is checked at apply, at recovery and again before every step, with
//!   the engine's own gates (planner-shaped steps inside two registered game
//!   library roots, unchanged roots, filesystems and drive health, catalogue
//!   binding, an Undo bound to its relocation);
//! - the catalogue and the transaction journal must belong to the same
//!   EmuWiz profile (the journal folder sits beside the catalogue). So a
//!   scratch profile can never move a game of another profile's library;
//! - it never runs a test plan, and the test authority never runs a
//!   production plan.
//!
//! Recovery needs an approval too, of the plan recorded in the interrupted
//! transaction's own journal: finishing or reversing a move is never
//! started by EmuWiz on its own.

use std::path::Path;

use super::engine::{self, Context};
use super::journal;
use super::model::{Plan, PlanKind};

/// Approval to execute exactly one plan. See the module documentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryApproval {
    plan_digest: String,
}

impl LibraryApproval {
    /// The person approved the plan with this digest, as shown to them.
    pub fn of_plan(plan_digest: &str) -> Self {
        Self {
            plan_digest: plan_digest.to_string(),
        }
    }

    /// The person asked for this interrupted transaction to be finished or
    /// reversed: covers the plan recorded in its journal. Never a permanent
    /// removal: finishing one deletes, so the person approves its exact plan
    /// as shown to them ([`Self::of_plan`]).
    pub fn to_recover(journal_root: &Path, txn_id: &str) -> Result<Self, String> {
        let loaded = engine::load(&Context::new(journal_root), txn_id)?;
        if matches!(loaded.plan.kind, PlanKind::Release { .. }) {
            return Err(
                "finishing this permanently deletes kept originals, so its exact plan has to be approved"
                    .into(),
            );
        }
        Ok(Self {
            plan_digest: journal::hex(&loaded.journal.plan_digest),
        })
    }

    pub(crate) fn covers(&self, ctx: &Context<'_>, plan: &Plan) -> Result<(), String> {
        if engine::plan_digest(plan) != self.plan_digest {
            return Err(super::authority::NOT_APPROVED.into());
        }
        let profile = |p: &Path| {
            let parent = p.parent()?;
            std::fs::canonicalize(parent).ok()
        };
        match (profile(&ctx.journal_root), profile(&plan.catalogue)) {
            (Some(journals), Some(catalogue)) if journals == catalogue => Ok(()),
            _ => Err(
                "the move's journal and the library it changes are not in the same EmuWiz profile; nothing was changed"
                    .into(),
            ),
        }
    }
}
