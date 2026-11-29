//! Read-only "Build Playing Library" planner: elect one representative
//! release per authoritatively-grouped game family and propose non-
//! destructive linked-library symlinks.
//!
//! See [`model`] for the identity rule and election contract, and
//! [`evidence`] for what counts as trusted release metadata.
//!
//! # What this pass is
//!
//! Core/planner only. There is deliberately no GUI surface, no sidebar
//! entry, and no filesystem mutation anywhere in this module:
//! [`build_playing_library_plan`] performs zero I/O - it works purely on
//! caller-supplied parsed-DAT facts.
//!
//! # Apply seam
//!
//! Elected operations map onto the existing linked-library apply path:
//! [`crate::dat::rename_apply`]'s durable-journal engine with
//! [`crate::dat::rom_organisation::OrganisationMode::BuildLinkedLibrary`]
//! produces exactly the needed no-clobber, crash-reconcilable,
//! rollback-safe symlink transactions for an approved subset of proposals.
//! Publisher Profiles Phase 2A reuses this builder as the transaction-shape
//! seam, then selects an explicit hardlink operation in the shared executor.
//! It still does not expose a GUI apply path or execute a transaction.

pub mod apply_adapter;
pub mod evidence;
pub mod matching;
pub mod model;
pub mod one_per_game;
pub mod output_profile;
pub mod retrodeck_projection;
pub mod romm_library_plan;
pub mod romm_projection;
pub mod verified_evidence_bridge;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::dat::dependency::DependencyState;
use crate::dat::dependency::graph::{DependencyGraph, SetRef};
use crate::dat::model::{DatEcosystem, ParsedDat};

pub use apply_adapter::build_playing_library_transaction;
pub use matching::match_loose_files_against_dat;
pub use model::{
    ArcadeCandidateEvidence, ArcadeWorkingStatus, CandidateEvidenceSummary, DestinationConflict,
    ElectedGame, ElectionExplanation, ExcludedCandidate, LinkedLibraryOperation,
    PlayingLibraryCandidate, PlayingLibraryPlan, PlayingLibraryPolicy, PlayingLibraryPolicyMode,
    RejectedCandidate, RejectedLauncher, ReleaseClass, RevisionNumber, UnresolvedGroup,
};
pub use output_profile::{
    LibraryOutputOwnership, LibraryOutputProfile, LibraryOutputProjection,
    inspect_library_output_ownership, project_generic_playing_library,
};
pub use retrodeck_projection::{
    RetroDeckProjectedGame, RetroDeckProjectionPlan, RetroDeckVisibility,
    build_retrodeck_projection, build_retrodeck_projection_transaction,
};
pub use romm_library_plan::{
    RommLibraryBlockReason, RommLibraryBlockedPlatform, RommLibraryOperationKind, RommLibraryPlan,
    RommLibraryPlanEntry, RommLibraryPlatformInput, build_romm_library_apply_transactions,
    build_romm_library_plan,
};
pub use romm_projection::{
    RommLibraryProjectionPlan, RommProjectedGame, RommVisibility, build_romm_projection,
    build_romm_projection_transaction, build_romm_projection_with_visibility,
};
pub use verified_evidence_bridge::{
    BridgeSkipReason, VerifiedEvidenceBridgeOutcome, bridge_verified_evidence,
};

/// How far a clone chain may be walked while resolving one family root.
///
/// Mirrors `crate::dat::dependency::MAX_DEPENDENCY_DEPTH`: far above any
/// legitimate catalogue depth, small enough that a corrupt cycle-bound
/// declaration turns into a defined stop instead of unbounded work.
const MAX_FAMILY_DEPTH: usize = 64;

/// One verified archive-to-catalogue match the planner may trust.
///
/// Producing this match is the caller's job (hash evidence against an
/// indexed catalogue), exactly like every other audit flow; this planner
/// never re-verifies and never guesses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatArchiveMatch {
    /// The untouched source file a playing-library link would point at -
    /// the launcher file (a CUE/GDI/M3U) for a multi-file release, or the
    /// sole file for an ordinary single-file release.
    pub archive_path: PathBuf,
    /// Index into [`ParsedDat::games`] this archive was verified against.
    /// For a multi-file release this is the entry [`Self::archive_path`]'s
    /// own primary track/disc verified against; [`Self::companion_paths`]
    /// need not each have their own distinct DAT entry (a CUE's `.bin`
    /// tracks each verify against their own `<rom>`, but the `.cue`/`.gdi`/
    /// `.m3u` file itself is never individually hashed by any real
    /// provider).
    pub dat_entry_index: usize,
    /// Every other file this release requires alongside
    /// [`Self::archive_path`] - already verified/safety-checked by the
    /// caller (see [`matching::detect_multi_file_matches`]). Empty for an
    /// ordinary single-file match, which behaves exactly as before this
    /// field existed.
    pub companion_paths: Vec<PathBuf>,
}

/// Everything one read-only planning run needs.
#[derive(Debug, Clone)]
pub struct PlayingLibraryRequest<'a> {
    /// The already-parsed catalogue whose facts back every decision.
    pub dat: &'a ParsedDat,
    pub matches: Vec<DatArchiveMatch>,
    /// Where proposed links will live under the eventual linked-library
    /// apply. Never created, read, or written during planning.
    pub destination_root: PathBuf,
    pub policy: PlayingLibraryPolicy,
}

/// Builds the read-only playing-library plan. Never touches the filesystem.
pub fn build_playing_library_plan(
    request: &PlayingLibraryRequest<'_>,
) -> Result<PlayingLibraryPlan, String> {
    // Candidate indexes must be real entries in the supplied catalogue: an
    // out-of-range match is a caller bug, not something to silently skip.
    for matched in &request.matches {
        if matched.dat_entry_index >= request.dat.games.len() {
            return Err(format!(
                "match names DAT entry {} but the catalogue has only {} games",
                matched.dat_entry_index,
                request.dat.games.len()
            ));
        }
    }

    if request.policy.mode == PlayingLibraryPolicyMode::Arcade
        && !matches!(
            request.dat.source.ecosystem,
            DatEcosystem::MAMEArcade | DatEcosystem::FBNeo
        )
    {
        return Err("arcade Playing Library policy requires a MAME or FBNeo DAT".to_string());
    }

    let graph = DependencyGraph::build(&request.dat.games);
    let mut name_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for game in &request.dat.games {
        *name_counts.entry(game.name.as_str()).or_default() += 1;
    }
    // Family root -> that family's matched archives, keyed by the resolved
    // root's declaration position so plan output is deterministic.
    let mut families: BTreeMap<usize, Vec<DatArchiveMatch>> = BTreeMap::new();
    let mut ordered: Vec<&DatArchiveMatch> = request.matches.iter().collect();
    ordered.sort_by(|a, b| {
        (a.dat_entry_index, &a.archive_path, &a.companion_paths).cmp(&(
            b.dat_entry_index,
            &b.archive_path,
            &b.companion_paths,
        ))
    });
    for matched in ordered {
        let root = resolve_family_root(&graph, matched.dat_entry_index);
        families.entry(root).or_default().push(matched.clone());
    }

    let mut plan = PlayingLibraryPlan {
        destination_root: request.destination_root.clone(),
        policy: request.policy.clone(),
        archives_examined: request.matches.len(),
        families_examined: families.len(),
        elected_games: Vec::new(),
        unresolved_groups: Vec::new(),
        exclusions: Vec::new(),
        singleton_families: 0,
        conflicts: Vec::new(),
        operations: Vec::new(),
        rejected_launchers: Vec::new(),
    };

    for (root_index, members) in &families {
        if members.len() == 1 {
            plan.singleton_families += 1;
        }
        let broken_relationship = members.iter().any(|member| {
            arcade_topology(&graph, member.dat_entry_index) == ArcadeTopology::Review
        });
        let duplicate_name = members.iter().any(|member| {
            name_counts
                .get(request.dat.games[member.dat_entry_index].name.as_str())
                .copied()
                .unwrap_or(0)
                > 1
        });
        let contradictory_revision = members.iter().any(|member| {
            evidence::dat_release_evidence(&request.dat.games[member.dat_entry_index].name)
                .contradictory_revision
        });
        if broken_relationship || duplicate_name || contradictory_revision {
            plan.unresolved_groups.push(UnresolvedGroup {
                family_root_name: request.dat.games[*root_index].name.clone(),
                tied_candidates: members.iter().map(|member| request.dat.games[member.dat_entry_index].name.clone()).collect(),
                reason: if broken_relationship {
                    "DAT parent/clone topology is missing, cyclic or ambiguous; review this group before selection"
                } else if duplicate_name {
                    "DAT contains duplicate game identities; review this group before selection"
                } else {
                    "DAT declares conflicting revision evidence; review this group before selection"
                }.into(),
            });
            continue;
        }
        if request.policy.mode == PlayingLibraryPolicyMode::Arcade {
            elect_arcade_family(request, *root_index, members, &mut plan, &graph);
        } else {
            elect_family(request, *root_index, members, &mut plan);
        }
    }
    mark_destination_conflicts(&mut plan);
    // A conflicted destination is reported, never proposed again: nothing in
    // this plan may overwrite it at apply time. Requirement 10: collision
    // handling covers the *whole* release atomically - if any one of a
    // release's own operations (launcher or a companion) collides, every
    // operation for that same election is excluded together, never just
    // the one colliding file (which would otherwise propose linking a CUE
    // without its BIN, or a BIN without its CUE).
    let conflicted_destinations: BTreeSet<&PathBuf> = plan
        .conflicts
        .iter()
        .flat_map(|conflict| &conflict.destinations)
        .collect();
    plan.operations = plan
        .elected_games
        .iter()
        .filter(|elected| {
            !elected
                .all_operations()
                .any(|operation| conflicted_destinations.contains(&operation.destination_path))
        })
        .flat_map(|elected| elected.all_operations().cloned())
        .collect();
    Ok(plan)
}

/// Replaces one election only with a candidate proved by the same DAT match
/// set as the preview. The caller must refresh that match set before accepting
/// an override. Names alone never authorize a cross-family relationship.
pub fn override_verified_candidate(
    plan: &PlayingLibraryPlan,
    dat: &ParsedDat,
    matches: &[DatArchiveMatch],
    family_root_name: &str,
    source_path: &Path,
) -> Result<PlayingLibraryPlan, String> {
    let graph = DependencyGraph::build(&dat.games);
    let roots: Vec<usize> = (0..dat.games.len())
        .filter(|index| {
            dat.games[*index].name == family_root_name
                && resolve_family_root(&graph, *index) == *index
        })
        .collect();
    if roots.len() != 1 {
        return Err("family identity is ambiguous or no longer available".into());
    }
    let root = roots[0];
    let mut members: Vec<DatArchiveMatch> = matches
        .iter()
        .filter(|matched| {
            matched.dat_entry_index < dat.games.len()
                && resolve_family_root(&graph, matched.dat_entry_index) == root
        })
        .cloned()
        .collect();
    members.sort_by(|a, b| {
        (a.dat_entry_index, &a.archive_path).cmp(&(b.dat_entry_index, &b.archive_path))
    });
    let chosen: Vec<usize> = members
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.archive_path == source_path)
        .map(|(index, _)| index)
        .collect();
    if chosen.len() != 1 {
        return Err("override source has no unique verified identity in this family".into());
    }
    if !plan
        .elected_games
        .iter()
        .any(|game| game.family_root_name == family_root_name)
        && !plan
            .unresolved_groups
            .iter()
            .any(|group| group.family_root_name == family_root_name)
    {
        return Err("family is not part of the reviewed plan".into());
    }
    let mut revised = plan.clone();
    revised
        .elected_games
        .retain(|game| game.family_root_name != family_root_name);
    revised
        .unresolved_groups
        .retain(|group| group.family_root_name != family_root_name);
    revised
        .exclusions
        .retain(|item| item.source_path != source_path);
    revised.operations.clear();
    let request = PlayingLibraryRequest {
        dat,
        matches: members.clone(),
        destination_root: plan.destination_root.clone(),
        policy: plan.policy.clone(),
    };
    let reasons: Vec<Vec<String>> = members
        .iter()
        .enumerate()
        .map(|(index, _)| {
            if index == chosen[0] {
                Vec::new()
            } else {
                vec!["a different verified release was chosen by individual override".into()]
            }
        })
        .collect();
    record_election(
        &mut revised,
        &request,
        root,
        &members,
        chosen[0],
        vec![
            "user selected this checksum-verified release after reviewing the alternatives".into(),
        ],
        &reasons,
    );
    revised.elected_games.sort_by(|a, b| {
        (
            &a.family_root_name,
            &a.dat_entry_name,
            &a.launcher_operation.source_path,
        )
            .cmp(&(
                &b.family_root_name,
                &b.dat_entry_name,
                &b.launcher_operation.source_path,
            ))
    });
    revised.conflicts.clear();
    mark_destination_conflicts(&mut revised);
    let conflicted: BTreeSet<&PathBuf> = revised
        .conflicts
        .iter()
        .flat_map(|conflict| &conflict.destinations)
        .collect();
    revised.operations = revised
        .elected_games
        .iter()
        .filter(|game| {
            !game
                .all_operations()
                .any(|operation| conflicted.contains(&operation.destination_path))
        })
        .flat_map(|game| game.all_operations().cloned())
        .collect();
    Ok(revised)
}

/// Walks declared parent/clone chains up to the family root.
///
/// The chain is the authoritative grouping evidence. A reference that does
/// not resolve uniquely (absent target, duplicated name/`id`, contradictory
/// name-vs-`id`) or a revisited node (cycle) stops the walk where it stands;
/// that entry becomes the root of its own subfamily. Nothing is ever merged
/// across a broken or ambiguous link - false negatives stay acceptable here,
/// exactly as everywhere else in this module. There is deliberately no
/// filename-similarity fallback anywhere in this file.
pub(crate) fn resolve_family_root(graph: &DependencyGraph<'_>, start: usize) -> usize {
    let mut visited = BTreeSet::new();
    let mut current = start;
    loop {
        if !visited.insert(current) || visited.len() > MAX_FAMILY_DEPTH {
            return current;
        }
        let Some(reference) = graph
            .game(current)
            .clone_of
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return current;
        };
        match graph.resolve_set(reference) {
            SetRef::Unique(parent) => current = parent,
            _ => return current,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArcadeTopology {
    Valid,
    Review,
}

/// Arcade cannot silently turn a broken parent/clone declaration into a new
/// family root. Console election retains its historical fail-closed family
/// splitting behavior; arcade election reports the broken topology instead.
fn arcade_topology(graph: &DependencyGraph<'_>, start: usize) -> ArcadeTopology {
    let mut visited = BTreeSet::new();
    let mut current = start;
    loop {
        if !visited.insert(current) || visited.len() > MAX_FAMILY_DEPTH {
            return ArcadeTopology::Review;
        }
        let Some(reference) = graph
            .game(current)
            .clone_of
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return ArcadeTopology::Valid;
        };
        match graph.resolve_set(reference) {
            SetRef::Unique(parent) => current = parent,
            SetRef::Absent | SetRef::Duplicate => return ArcadeTopology::Review,
        }
    }
}

fn arcade_status_label(status: ArcadeWorkingStatus) -> &'static str {
    match status {
        ArcadeWorkingStatus::Working => "working",
        ArcadeWorkingStatus::Imperfect => "imperfect",
        ArcadeWorkingStatus::NotWorking => "not working",
        ArcadeWorkingStatus::Unknown => "unknown",
    }
}

fn arcade_dependency_label(state: DependencyState) -> &'static str {
    match state {
        DependencyState::NotApplicable => "no declared dependencies",
        DependencyState::NotEvaluated => "dependency state not evaluated",
        DependencyState::Satisfied => "dependencies complete",
        DependencyState::Missing => "missing dependency",
        DependencyState::Ambiguous => "ambiguous dependency",
        DependencyState::Cycle => "cyclic dependency",
        DependencyState::Contradictory => "contradictory dependency metadata",
        DependencyState::Unsupported => "unsupported dependency structure",
        DependencyState::EvidenceUnavailable => "dependency evidence unavailable",
    }
}

fn arcade_candidate_eligible(evidence: ArcadeCandidateEvidence) -> bool {
    evidence.eligible_storage() && evidence.status_rank().is_some()
}

/// Arcade election is intentionally a small policy layer over the existing
/// family grouping and dependency evidence. It does not resolve topology or
/// dependencies a second time.
fn elect_arcade_family(
    request: &PlayingLibraryRequest<'_>,
    root_index: usize,
    members: &[DatArchiveMatch],
    plan: &mut PlayingLibraryPlan,
    graph: &DependencyGraph<'_>,
) {
    if members
        .iter()
        .any(|member| arcade_topology(graph, member.dat_entry_index) == ArcadeTopology::Review)
    {
        plan.unresolved_groups.push(UnresolvedGroup {
            family_root_name: request.dat.games[root_index].name.clone(),
            tied_candidates: members
                .iter()
                .map(|member| request.dat.games[member.dat_entry_index].name.clone())
                .collect(),
            reason: "REVIEW_REQUIRED: parent/clone topology is ambiguous, missing, or cyclic"
                .to_string(),
        });
        return;
    }

    let parent_position = members
        .iter()
        .position(|member| member.dat_entry_index == root_index);
    let parent_evidence =
        parent_position.map(|position| arcade_evidence(request, &members[position]));

    // An unknown parent is not proof that the parent is unusable. Refuse to
    // replace it with a clone until the caller supplies complete evidence.
    if let Some(parent) = parent_evidence
        && parent.working_status == ArcadeWorkingStatus::Unknown
        && parent.scan_complete
    {
        finish_arcade_review(
            request,
            root_index,
            members,
            plan,
            "REVIEW_REQUIRED: parent working status is unknown; a clone cannot replace it safely",
        );
        return;
    }

    let parent_is_eligible = parent_evidence.is_some_and(arcade_candidate_eligible);
    let parent_fallback_allowed = parent_is_eligible
        || match parent_evidence {
            None => members
                .iter()
                .all(|member| arcade_evidence(request, member).scan_complete),
            Some(parent) => {
                parent.scan_complete
                    && (parent.working_status == ArcadeWorkingStatus::NotWorking
                        || !parent.eligible_storage())
            }
        };

    let mut eligible: Vec<usize> = Vec::new();
    for (position, member) in members.iter().enumerate() {
        let evidence = arcade_evidence(request, member);
        if arcade_candidate_eligible(evidence)
            && (parent_is_eligible
                || parent_position != Some(position)
                || evidence.working_status == ArcadeWorkingStatus::Working)
        {
            eligible.push(position);
        }
    }

    if !parent_fallback_allowed {
        if let Some(parent) = parent_evidence
            && !arcade_candidate_eligible(parent)
            && parent.scan_complete
        {
            finish_arcade_review(
                request,
                root_index,
                members,
                plan,
                "REVIEW_REQUIRED: parent is not proven working or structurally ineligible",
            );
        } else {
            finish_arcade_review(
                request,
                root_index,
                members,
                plan,
                "REVIEW_REQUIRED: complete arcade working/dependency evidence is unavailable",
            );
        }
        return;
    }

    if eligible.is_empty() {
        finish_arcade_review(
            request,
            root_index,
            members,
            plan,
            "REVIEW_REQUIRED: no working or imperfect candidate has complete dependency evidence",
        );
        return;
    }

    // Status is the primary quality ordering. Parent preference breaks only
    // equal-status ties; no filename or popularity fallback exists.
    eligible.sort_by_key(|position| {
        let evidence = arcade_evidence(request, &members[*position]);
        (
            evidence.status_rank().unwrap_or(u8::MAX),
            if Some(*position) == parent_position {
                0
            } else {
                1
            },
            members[*position].dat_entry_index,
        )
    });
    let best_key = {
        let position = eligible[0];
        let evidence = arcade_evidence(request, &members[position]);
        (
            evidence.status_rank().unwrap_or(u8::MAX),
            if Some(position) == parent_position {
                0
            } else {
                1
            },
        )
    };
    let tied: Vec<usize> = eligible
        .iter()
        .copied()
        .filter(|position| {
            let evidence = arcade_evidence(request, &members[*position]);
            (
                evidence.status_rank().unwrap_or(u8::MAX),
                if Some(*position) == parent_position {
                    0
                } else {
                    1
                },
            ) == best_key
        })
        .collect();
    if tied.len() > 1 {
        finish_arcade_review(
            request,
            root_index,
            members,
            plan,
            "REVIEW_REQUIRED: multiple equally eligible arcade candidates remain",
        );
        return;
    }

    let winner = eligible[0];
    let winner_evidence = arcade_evidence(request, &members[winner]);
    let mut reasons = vec![Vec::new(); members.len()];
    for position in 0..members.len() {
        if position == winner {
            continue;
        }
        let evidence = arcade_evidence(request, &members[position]);
        reasons[position].push(format!(
            "{}; {}",
            arcade_status_label(evidence.working_status),
            arcade_dependency_label(evidence.dependency_state)
        ));
    }
    let mut steps = Vec::new();
    let winner_name = request.dat.games[members[winner].dat_entry_index]
        .name
        .clone();
    if Some(winner) == parent_position {
        steps.push("Parent selected: working and dependency-complete.".to_string());
    } else if parent_evidence.is_some_and(|e| e.working_status == ArcadeWorkingStatus::NotWorking) {
        steps.push(format!(
            "Working clone selected because the parent is known not to work: {winner_name}."
        ));
    } else {
        steps.push(format!(
            "Arcade candidate selected with {} status and dependency-complete evidence: {winner_name}.",
            arcade_status_label(winner_evidence.working_status)
        ));
    }
    record_election(plan, request, root_index, members, winner, steps, &reasons);
}

fn arcade_evidence(
    request: &PlayingLibraryRequest<'_>,
    member: &DatArchiveMatch,
) -> ArcadeCandidateEvidence {
    request
        .policy
        .arcade_evidence
        .get(&member.dat_entry_index)
        .copied()
        .unwrap_or_else(ArcadeCandidateEvidence::unknown)
}

fn finish_arcade_review(
    request: &PlayingLibraryRequest<'_>,
    root_index: usize,
    members: &[DatArchiveMatch],
    plan: &mut PlayingLibraryPlan,
    reason: &str,
) {
    plan.unresolved_groups.push(UnresolvedGroup {
        family_root_name: request.dat.games[root_index].name.clone(),
        tied_candidates: members
            .iter()
            .map(|member| request.dat.games[member.dat_entry_index].name.clone())
            .collect(),
        reason: reason.to_string(),
    });
}

/// One family's full election: class-exclusion filter, then the fixed tier
/// sequence region -> language -> revision -> declared parent, narrating
/// every elimination. No alphabetical fallback; no score.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DumpQuality {
    Good = 0,
    Uncertain = 1,
    NoDump = 2,
}

impl DumpQuality {
    fn label(self) -> &'static str {
        match self {
            Self::Good => "verified good dump",
            Self::Uncertain => "BAD_DUMP or uncertain DAT status",
            Self::NoDump => "NO_DUMP",
        }
    }
}

fn dump_quality(game: &crate::dat::model::DatGameEntry) -> DumpQuality {
    let mut result = DumpQuality::Good;
    for rom in &game.roms {
        match rom
            .status
            .as_deref()
            .map(str::trim)
            .filter(|status| !status.is_empty())
        {
            Some(status) if status.eq_ignore_ascii_case("nodump") => return DumpQuality::NoDump,
            Some(status) if status.eq_ignore_ascii_case("good") => {}
            Some(_) => result = DumpQuality::Uncertain,
            None => {}
        }
    }
    result
}

fn elect_family(
    request: &PlayingLibraryRequest<'_>,
    root_index: usize,
    members: &[DatArchiveMatch],
    plan: &mut PlayingLibraryPlan,
) {
    let evidence_of =
        |dat_index: usize| evidence::dat_release_evidence(&request.dat.games[dat_index].name);
    let name_of = |dat_index: usize| -> String { request.dat.games[dat_index].name.clone() };
    let position_name = |position: usize| -> String { name_of(members[position].dat_entry_index) };

    // Tier 0: explicit class exclusion. A candidate is excluded only when
    // its canonical DAT name carries a matching strict token; unknown
    // release status is never excluded by anything.
    let mut survivors: Vec<usize> = Vec::new();
    for (position, member) in members.iter().enumerate() {
        if dump_quality(&request.dat.games[member.dat_entry_index]) == DumpQuality::NoDump {
            plan.exclusions.push(ExcludedCandidate {
                dat_entry_name: name_of(member.dat_entry_index),
                source_path: member.archive_path.clone(),
                excluded_classes: vec!["DAT status NO_DUMP".into()],
            });
            continue;
        }
        let classes_found = evidence_of(member.dat_entry_index).release_classes.clone();
        let excluded: Vec<ReleaseClass> = classes_found
            .iter()
            .copied()
            .filter(|class| request.policy.excluded_release_classes.contains(class))
            .collect();
        if excluded.is_empty() {
            survivors.push(position);
        } else {
            plan.exclusions.push(ExcludedCandidate {
                dat_entry_name: name_of(member.dat_entry_index),
                source_path: member.archive_path.clone(),
                excluded_classes: excluded
                    .iter()
                    .map(|class| class.label().to_string())
                    .collect(),
            });
        }
    }
    if survivors.is_empty() {
        return;
    }
    if survivors.iter().all(|position| {
        dump_quality(&request.dat.games[members[*position].dat_entry_index]) != DumpQuality::Good
    }) {
        plan.unresolved_groups.push(UnresolvedGroup {
            family_root_name: request.dat.games[root_index].name.clone(),
            tied_candidates: survivors
                .iter()
                .map(|position| name_of(members[*position].dat_entry_index))
                .collect(),
            reason:
                "only BAD_DUMP or uncertain DAT dump status is available; review before selection"
                    .into(),
        });
        return;
    }

    let mut reasons: Vec<Vec<String>> = vec![Vec::new(); members.len()];
    let mut steps: Vec<String> = Vec::new();

    run_rank_tier(
        "DAT dump quality",
        true,
        &mut survivors,
        &mut reasons,
        &mut steps,
        |position| dump_quality(&request.dat.games[members[position].dat_entry_index]) as usize,
        |position| {
            dump_quality(&request.dat.games[members[position].dat_entry_index])
                .label()
                .into()
        },
        "DAT declares BAD_DUMP or uncertain status",
        &position_name,
    );

    // The policy-empty case disables its tier entirely: no preference was
    // expressed, so that field must not decide or explain anything.
    run_rank_tier(
        "preferred region",
        !request.policy.preferred_regions.is_empty(),
        &mut survivors,
        &mut reasons,
        &mut steps,
        |position| {
            rank_in_preference(
                &evidence_of(members[position].dat_entry_index).regions,
                &request.policy.preferred_regions,
            )
        },
        |position| {
            preference_label(
                &evidence_of(members[position].dat_entry_index).regions,
                &request.policy.preferred_regions,
            )
        },
        "lower preferred-region rank",
        &position_name,
    );
    run_rank_tier(
        "preferred language",
        !request.policy.preferred_languages.is_empty(),
        &mut survivors,
        &mut reasons,
        &mut steps,
        |position| {
            rank_in_preference(
                &evidence_of(members[position].dat_entry_index).languages,
                &request.policy.preferred_languages,
            )
        },
        |position| {
            preference_label(
                &evidence_of(members[position].dat_entry_index).languages,
                &request.policy.preferred_languages,
            )
        },
        "lower preferred-language rank",
        &position_name,
    );

    if request.policy.prefer_newest_revision && survivors.len() > 1 {
        run_revision_tier(
            &mut survivors,
            &mut reasons,
            &mut steps,
            &position_name,
            |position| evidence_of(members[position].dat_entry_index).revision,
        );
    }

    if request.policy.prefer_parent && survivors.len() > 1 {
        keep_declared_parents(
            root_index,
            &mut survivors,
            &mut reasons,
            &mut steps,
            members,
            &name_of,
        );
    }

    if survivors.len() == 1 {
        if steps.is_empty() {
            steps.push("the only election-eligible release in its family".to_string());
        }
        record_election(
            plan,
            request,
            root_index,
            members,
            survivors[0],
            steps,
            &reasons,
        );
    } else {
        finish_unresolved(request, root_index, members, &survivors, plan);
    }
}

/// A rank tier: every candidate is ranked against the ordered preference
/// list; the best rank survives, the rest are narrated away. No preference
/// expressed (empty list) or a single survivor disables the tier entirely.
// Each argument is a distinct in/out channel of one election pass (the
// mutable survivor set, its per-member reason and step logs, and several
// pure closures the caller composes per tier); bundling them into a struct
// would only move the same 10 fields behind one name without making any
// call site clearer.
#[allow(clippy::too_many_arguments)]
fn run_rank_tier(
    tier_label: &'static str,
    enabled: bool,
    survivors: &mut Vec<usize>,
    reasons: &mut [Vec<String>],
    steps: &mut Vec<String>,
    rank_of: impl Fn(usize) -> usize,
    label_of: impl Fn(usize) -> String,
    loser_reason: &'static str,
    position_name: &dyn Fn(usize) -> String,
) {
    if !enabled || survivors.len() <= 1 {
        return;
    }
    let mut ranked: Vec<(usize, usize)> = survivors
        .iter()
        .copied()
        .map(|position| (rank_of(position), position))
        .collect();
    ranked.sort();
    let best_rank = ranked[0].0;
    let eliminated: Vec<usize> = ranked
        .iter()
        .filter(|(rank, _)| *rank != best_rank)
        .map(|(_, position)| *position)
        .collect();
    if eliminated.is_empty() {
        return;
    }
    let winner = ranked[0].1;
    survivors.retain(|position| rank_of(*position) == best_rank);
    for position in &eliminated {
        reasons[*position].push(loser_reason.to_string());
    }
    steps.push(format!(
        "{} {} ranked above {}",
        tier_label,
        label_of(winner),
        joined_names(&eliminated, position_name),
    ));
}

/// The newest strictly-verified revision wins when the policy enables it.
/// Entries without any revision token lose only when some other entry has
/// one - absence alone never decides, and equal revisions all tie on.
fn run_revision_tier(
    survivors: &mut Vec<usize>,
    reasons: &mut [Vec<String>],
    steps: &mut Vec<String>,
    position_name: &dyn Fn(usize) -> String,
    revision_of: impl Fn(usize) -> Option<RevisionNumber>,
) {
    let newest = survivors
        .iter()
        .filter_map(|position| revision_of(*position))
        .max();
    let Some(newest_revision) = newest else {
        return; // nobody has verified revision evidence; undecided here
    };
    let keeps = |position: usize| revision_of(position) == Some(newest_revision);
    let eliminated: Vec<usize> = survivors
        .iter()
        .copied()
        .filter(|position| !keeps(*position))
        .collect();
    if eliminated.is_empty() {
        return;
    }
    survivors.retain(|position| keeps(*position));
    for position in &eliminated {
        reasons[*position].push(format!(
            "older or absent verified revision (newest verified is {})",
            format_revision(&newest_revision)
        ));
    }
    steps.push(format!(
        "verified revision {} ranked above older or unverified revisions ({})",
        format_revision(&newest_revision),
        joined_names(&eliminated, position_name),
    ));
}

/// Keeps entries that are themselves the declared family parent. Tiers that
/// cannot distinguish anything (no parent among survivors, or all of them
/// are parents) are skipped, never guessed.
fn keep_declared_parents(
    root_index: usize,
    survivors: &mut Vec<usize>,
    reasons: &mut [Vec<String>],
    steps: &mut Vec<String>,
    members: &[DatArchiveMatch],
    name_of: &dyn Fn(usize) -> String,
) {
    let keeps = |position: usize| members[position].dat_entry_index == root_index;
    if !survivors.iter().copied().any(keeps) {
        return;
    }
    let eliminated: Vec<usize> = survivors
        .iter()
        .copied()
        .filter(|position| !keeps(*position))
        .collect();
    if eliminated.is_empty() {
        return;
    }
    survivors.retain(|position| keeps(*position));
    for position in &eliminated {
        reasons[*position].push("a clone of the declared parent".to_string());
    }
    steps.push(format!(
        "the declared parent ranked above its clones ({})",
        position_names(&eliminated, members, name_of),
    ));
}

fn joined_names(positions: &[usize], position_name: &dyn Fn(usize) -> String) -> String {
    positions
        .iter()
        .map(|position| position_name(*position))
        .collect::<Vec<_>>()
        .join(", ")
}

fn position_names(
    positions: &[usize],
    members: &[DatArchiveMatch],
    name_of: &dyn Fn(usize) -> String,
) -> String {
    positions
        .iter()
        .map(|position| name_of(members[*position].dat_entry_index))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Records an elected game and its proposed linked-library operation(s).
/// The launcher operation points at the original archive/launcher path
/// verbatim; each companion (if any) points at its own untouched source
/// file - planning never rewrites, reorders, or renames source material.
fn record_election(
    plan: &mut PlayingLibraryPlan,
    request: &PlayingLibraryRequest<'_>,
    root_index: usize,
    members: &[DatArchiveMatch],
    winner_position: usize,
    mut steps: Vec<String>,
    reasons: &[Vec<String>],
) {
    let evidence_summary_of = |position: usize| -> CandidateEvidenceSummary {
        let member = &members[position];
        let entry = &request.dat.games[member.dat_entry_index];
        let release_evidence = evidence::dat_release_evidence(&entry.name);
        CandidateEvidenceSummary {
            dump_quality: dump_quality(entry).label().into(),
            regions: release_evidence.regions,
            languages: release_evidence.languages,
            revision: release_evidence.revision.as_ref().map(format_revision),
            is_declared_parent: member.dat_entry_index == root_index,
            is_declared_clone: entry.clone_of.is_some(),
            companion_file_count: member.companion_paths.len(),
        }
    };
    let rejected = (0..members.len())
        .filter(|position| *position != winner_position && !reasons[*position].is_empty())
        .map(|position| RejectedCandidate {
            dat_entry_name: request.dat.games[members[position].dat_entry_index]
                .name
                .clone(),
            source_path: members[position].archive_path.clone(),
            reasons: reasons[position].clone(),
            evidence: evidence_summary_of(position),
        })
        .collect();
    let winner_evidence = evidence_summary_of(winner_position);
    let member = &members[winner_position];
    let launcher_operation = LinkedLibraryOperation {
        source_path: member.archive_path.clone(),
        destination_path: proposed_destination(&plan.destination_root, &member.archive_path),
    };
    let companion_operations: Vec<LinkedLibraryOperation> = member
        .companion_paths
        .iter()
        .map(|companion| LinkedLibraryOperation {
            source_path: companion.clone(),
            destination_path: proposed_destination(&plan.destination_root, companion),
        })
        .collect();
    if !companion_operations.is_empty() {
        steps.push(format!(
            "{} companion file(s) required to play this release are included alongside it",
            companion_operations.len()
        ));
    }
    plan.operations.push(launcher_operation.clone());
    plan.operations.extend(companion_operations.iter().cloned());
    plan.elected_games.push(ElectedGame {
        dat_entry_name: request.dat.games[member.dat_entry_index].name.clone(),
        family_root_name: request.dat.games[root_index].name.clone(),
        explanation: ElectionExplanation {
            steps,
            rejected,
            winner_evidence,
        },
        launcher_operation,
        companion_operations,
    });
}

/// Deterministic unresolve record: names only, fixed reason text.
fn finish_unresolved(
    request: &PlayingLibraryRequest<'_>,
    root_index: usize,
    members: &[DatArchiveMatch],
    survivors: &[usize],
    plan: &mut PlayingLibraryPlan,
) {
    plan.unresolved_groups.push(UnresolvedGroup {
        family_root_name: request.dat.games[root_index].name.clone(),
        tied_candidates: survivors
            .iter()
            .map(|position| {
                request.dat.games[members[*position].dat_entry_index]
                    .name
                    .clone()
            })
            .collect(),
        reason: "candidates remain indistinguishable under this policy after every trusted \
                 field was compared; no alphabetical or arbitrary fallback exists"
            .to_string(),
    });
}

/// Ranks a candidate's parsed tokens against the ordered preference list:
/// the earliest preferred value with any case-insensitive match wins; no
/// match anywhere ranks last. Never called "bad" - only "ranked below".
fn rank_in_preference(values: &[String], preferences: &[String]) -> usize {
    for (index, preference) in preferences.iter().enumerate() {
        if preference.eq_ignore_ascii_case("Other")
            && !values.iter().any(|value| {
                preferences.iter().any(|known| {
                    !known.eq_ignore_ascii_case("Other") && known.eq_ignore_ascii_case(value)
                })
            })
        {
            return index;
        }
        if values
            .iter()
            .any(|value| value.eq_ignore_ascii_case(preference))
        {
            return index;
        }
    }
    preferences.len()
}

/// Human label of a candidate's best matched preferred value, used only in
/// narration lines.
fn preference_label(values: &[String], preferences: &[String]) -> String {
    for preference in preferences {
        if preference.eq_ignore_ascii_case("Other")
            && !values.iter().any(|value| {
                preferences.iter().any(|known| {
                    !known.eq_ignore_ascii_case("Other") && known.eq_ignore_ascii_case(value)
                })
            })
        {
            return "\"Other / unlisted region\"".into();
        }
        if values
            .iter()
            .any(|value| value.eq_ignore_ascii_case(preference))
        {
            return format!("\"{}\"", preference);
        }
    }
    "\"(no match)\"".to_string()
}

/// Renders a parsed revision as its canonical DAT token text.
pub fn format_revision(revision: &RevisionNumber) -> String {
    let mut text = revision.major.to_string();
    if revision.minor > 0 {
        text.push('.');
        text.push_str(&revision.minor.to_string());
    }
    if revision.letter != '\0' {
        text.push(revision.letter);
    }
    text
}

/// The destination one proposed link would occupy: the destination root plus
/// the source archive's own file name. Planning never renames anything; the
/// display-name question belongs to a later milestone.
fn proposed_destination(destination_root: &Path, source_path: &Path) -> PathBuf {
    match source_path.file_name() {
        Some(file_name) => destination_root.join(file_name),
        None => destination_root.join(source_path),
    }
}

/// Detects destinations two different elections would fight over and marks
/// them as conflicts - planning never resolves a name clash by overwriting.
/// Case-insensitive clashes (casefolded equality) count too, matching the
/// destination discipline of the existing organisation planner.
///
/// Every operation an election proposes is checked - launcher and every
/// companion alike - so a collision on a companion file (e.g. two
/// different CUE-based releases each proposing a `track01.bin` at the
/// same destination) is caught exactly like a launcher collision. See
/// requirement 10 in the module's own design notes: [`build_playing_library_plan`]
/// then excludes a conflicted election's operations *as a whole*, never
/// just the one colliding file, so a release is never proposed half
/// linked.
fn mark_destination_conflicts(plan: &mut PlayingLibraryPlan) {
    let mut seen: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for (index, elected) in plan.elected_games.iter().enumerate() {
        for operation in elected.all_operations() {
            let Some(basename) = operation.destination_path.file_name() else {
                continue;
            };
            seen.entry(basename.to_string_lossy().to_ascii_lowercase())
                .or_default()
                .insert(index);
        }
    }
    let clashing: Vec<(String, BTreeSet<usize>)> = seen
        .into_iter()
        .filter(|(_, indexes)| indexes.len() > 1)
        .collect();
    for (basename, indexes) in clashing {
        let indexes: Vec<usize> = indexes.into_iter().collect();
        let conflict = DestinationConflict {
            destination_basename: basename.clone(),
            contenders: indexes
                .iter()
                .map(|index| plan.elected_games[*index].dat_entry_name.clone())
                .collect(),
            destinations: indexes
                .iter()
                .filter_map(|index| {
                    plan.elected_games[*index]
                        .all_operations()
                        .find(|operation| {
                            operation.destination_path.file_name().is_some_and(|name| {
                                name.to_string_lossy().to_ascii_lowercase() == basename
                            })
                        })
                        .map(|operation| operation.destination_path.clone())
                })
                .collect(),
        };
        plan.conflicts.push(conflict);
    }
}

#[cfg(test)]
mod tests;
