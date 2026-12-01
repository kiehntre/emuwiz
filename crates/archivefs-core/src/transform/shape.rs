//! The only step sequences the engine executes.
//!
//! A plan's steps, point of no return and retained path are a pure function
//! of its kind, strategy, transaction id, the two library roots and the two
//! game paths. The planners build plans with these functions, and the
//! engine re-derives them and refuses any plan that differs (at apply, at
//! recovery and before every step). So an edited or forged plan, including
//! one read back from a journal, cannot rename or unlink anything the
//! planner would not have: every path a step touches lies inside one of the
//! two authorised roots, in the game's own folder or the engine's private
//! folder beside it.

use std::path::{Component, Path, PathBuf};

use super::model::{Expect, Plan, PlanKind, Step, Strategy};

pub(crate) fn plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

/// One file of a plan, as the step sequence sees it.
#[derive(Clone)]
pub(crate) struct Moving {
    pub source: PathBuf,
    pub destination: PathBuf,
    /// Whether the library has a row to move with it.
    pub bound: bool,
    /// Release plans: whether this file's kept original is removed.
    pub released: bool,
}

pub(crate) fn moving(plan: &Plan) -> Vec<Moving> {
    plan.members()
        .map(|m| Moving {
            source: m.source_path.clone(),
            destination: m.destination_path.clone(),
            bound: m.catalogue_binding.is_some(),
            released: m.published_identity.is_some(),
        })
        .collect()
}

/// The private file name of member `index` in a staging, retention or
/// discard folder.
fn payload(index: usize) -> String {
    match index {
        0 => "payload".into(),
        i => format!("payload-{i}"),
    }
}

/// The folder every member leaves and the folder every member enters.
fn folders(members: &[Moving]) -> Result<(PathBuf, PathBuf), String> {
    let lead = members.first().ok_or("the plan has no file")?;
    Ok((
        lead.source
            .parent()
            .ok_or("the source has no folder")?
            .to_path_buf(),
        lead.destination
            .parent()
            .ok_or("the destination has no folder")?
            .to_path_buf(),
    ))
}

fn commits(members: &[Moving], reverse: bool) -> impl Iterator<Item = Step> + '_ {
    members
        .iter()
        .enumerate()
        .filter(|(_, m)| m.bound)
        .map(move |(member, _)| Step::CommitCatalogue { reverse, member })
}

/// Every step, the point of no return, and where each original is kept.
type Steps = (Vec<Step>, usize, Vec<Option<PathBuf>>);

/// (steps, point of no return, retained originals by member) of a
/// relocation. Every copy is verified and published before the first
/// catalogue commit, and every commit happens before the first original is
/// retired, so on two drives the library never names a missing file.
pub(crate) fn forward(
    strategy: Strategy,
    members: &[Moving],
    sroot: &Path,
    droot: &Path,
    txn_id: &str,
) -> Result<Steps, String> {
    let (source_parent, destination_dir) = folders(members)?;
    let mut steps = vec![Step::CheckPreconditions];
    Ok(match strategy {
        Strategy::AtomicRename => {
            steps.extend(members.iter().enumerate().map(|(member, m)| Step::Rename {
                from: m.source.clone(),
                to: m.destination.clone(),
                roots: vec![sroot.into(), droot.into()],
                expect: Expect::Original,
                member,
            }));
            steps.extend(commits(members, false));
            let pnr = steps.len() - 1;
            steps.push(Step::FinalVerify);
            (steps, pnr, vec![None; members.len()])
        }
        Strategy::CopyVerifyRetire => {
            let staging = destination_dir.join(format!(".emuwiz-transform-{txn_id}"));
            let retired_dir = source_parent.join(format!(".emuwiz-retired-{txn_id}"));
            let retired: Vec<PathBuf> = (0..members.len())
                .map(|i| retired_dir.join(payload(i)))
                .collect();
            steps.push(Step::CreatePrivateDir {
                dir: staging.clone(),
                root: droot.into(),
            });
            steps.push(Step::CreatePrivateDir {
                dir: retired_dir,
                root: sroot.into(),
            });
            for member in 0..members.len() {
                let staged = staging.join(payload(member));
                steps.push(Step::CopyToStaging {
                    staged: staged.clone(),
                    member,
                });
                steps.push(Step::VerifyStaged { staged, member });
            }
            steps.extend(members.iter().enumerate().map(|(member, m)| Step::Rename {
                from: staging.join(payload(member)),
                to: m.destination.clone(),
                roots: vec![droot.into()],
                expect: Expect::Staged,
                member,
            }));
            steps.extend(commits(members, false));
            let pnr = steps.len();
            steps.extend(members.iter().enumerate().map(|(member, m)| Step::Rename {
                from: m.source.clone(),
                to: retired[member].clone(),
                roots: vec![sroot.into()],
                expect: Expect::Original,
                member,
            }));
            steps.push(Step::RemovePrivateDir {
                dir: staging,
                root: droot.into(),
            });
            steps.push(Step::FinalVerify);
            (steps, pnr, retired.into_iter().map(Some).collect())
        }
    })
}

/// (steps, point of no return) of the Undo of a relocation; `retired` is
/// the relocation's retained original of each member.
pub(crate) fn undo(
    strategy: Strategy,
    members: &[Moving],
    retired: &[Option<PathBuf>],
    sroot: &Path,
    droot: &Path,
    undo_id: &str,
) -> Result<(Vec<Step>, usize), String> {
    let (_, dest_parent) = folders(members)?;
    let mut steps = vec![Step::CheckPreconditions];
    Ok(match strategy {
        Strategy::AtomicRename => {
            steps.extend(members.iter().enumerate().map(|(member, m)| Step::Rename {
                from: m.destination.clone(),
                to: m.source.clone(),
                roots: vec![sroot.into(), droot.into()],
                expect: Expect::Published,
                member,
            }));
            steps.extend(commits(members, true));
            let pnr = steps.len() - 1;
            steps.push(Step::FinalVerify);
            (steps, pnr)
        }
        Strategy::CopyVerifyRetire => {
            let retired: Vec<&PathBuf> = retired
                .iter()
                .map(|r| {
                    r.as_ref()
                        .ok_or("the relocation recorded no retained original")
                })
                .collect::<Result<_, _>>()?;
            if retired.len() != members.len() {
                return Err("the relocation recorded too few retained originals".into());
            }
            let retired_dir = retired[0]
                .parent()
                .ok_or("invalid retained path")?
                .to_path_buf();
            let private = dest_parent.join(format!(".emuwiz-transform-{undo_id}"));
            steps.extend(members.iter().enumerate().map(|(member, m)| Step::Rename {
                from: retired[member].clone(),
                to: m.source.clone(),
                roots: vec![sroot.into()],
                expect: Expect::Original,
                member,
            }));
            steps.extend(commits(members, true));
            steps.push(Step::CreatePrivateDir {
                dir: private.clone(),
                root: droot.into(),
            });
            steps.extend(members.iter().enumerate().map(|(member, m)| Step::Rename {
                from: m.destination.clone(),
                to: private.join(payload(member)),
                roots: vec![droot.into()],
                expect: Expect::Published,
                member,
            }));
            let pnr = steps.len();
            steps.extend(
                members
                    .iter()
                    .enumerate()
                    .map(|(member, m)| Step::DiscardDuplicate {
                        path: private.join(payload(member)),
                        keeper: m.source.clone(),
                        root: droot.into(),
                        member,
                    }),
            );
            steps.push(Step::RemovePrivateDir {
                dir: private,
                root: droot.into(),
            });
            steps.push(Step::RemovePrivateDir {
                dir: retired_dir,
                root: sroot.into(),
            });
            steps.push(Step::FinalVerify);
            (steps, pnr)
        }
    })
}

/// (steps, point of no return) of removing the originals a move kept.
pub(crate) fn release(
    members: &[Moving],
    retired: &[Option<PathBuf>],
    sroot: &Path,
) -> Result<(Vec<Step>, usize), String> {
    let mut steps = vec![Step::CheckPreconditions];
    let pnr = steps.len();
    for (member, m) in members.iter().enumerate().filter(|(_, m)| m.released) {
        let path = retired
            .get(member)
            .and_then(Option::as_ref)
            .ok_or("the move kept no original")?;
        steps.push(Step::DiscardDuplicate {
            path: path.clone(),
            keeper: m.destination.clone(),
            root: sroot.into(),
            member,
        });
    }
    if steps.len() == pnr {
        return Err("there is no original to remove".into());
    }
    if members.iter().all(|m| m.released) {
        let dir = retired[0]
            .as_ref()
            .and_then(|p| p.parent())
            .ok_or("the move kept no original")?;
        steps.push(Step::RemovePrivateDir {
            dir: dir.into(),
            root: sroot.into(),
        });
    }
    steps.push(Step::FinalVerify);
    Ok((steps, pnr))
}

/// Refuses a plan whose shape is not exactly what its own identity fields
/// imply, or whose paths are not plain absolute paths of a game directly
/// inside a folder of its library root.
pub(crate) fn validate(plan: &Plan) -> Result<(), String> {
    let refuse = |why: &str| {
        Err(format!(
            "the plan is not one the planner produces ({why}); nothing was changed"
        ))
    };
    let ids_ok = super::journal::valid_txn_id(&plan.txn_id)
        && match &plan.kind {
            PlanKind::Undo { of_txn, .. } | PlanKind::Release { of_txn, .. } => {
                super::journal::valid_txn_id(of_txn) && of_txn != &plan.txn_id
            }
            PlanKind::Relocate => true,
        };
    if !ids_ok {
        return refuse("a transaction id is malformed");
    }
    let (sroot, droot) = (&plan.source_root.path, &plan.destination_root.path);
    let members = moving(plan);
    let parents = folders(&members)?;
    for (i, m) in members.iter().enumerate() {
        for (path, root) in [(&m.source, sroot), (&m.destination, droot)] {
            if !plain_absolute(path) || !plain_absolute(root) {
                return refuse("a path is not a plain absolute path");
            }
            let Ok(rel) = path.strip_prefix(root) else {
                return refuse("a game path lies outside its library root");
            };
            if rel.components().count() < 1 || path.file_name().is_none() {
                return refuse("a game path names no file in its root");
            }
        }
        // A released game may have been moved or renamed since, even back to
        // where it was; nothing is renamed by a release.
        if matches!(plan.kind, PlanKind::Release { .. }) {
            if members[..i].iter().any(|o| {
                o.source == m.source || (o.released && m.released && o.destination == m.destination)
            }) || m.source.parent() != Some(parents.0.as_path())
            {
                return refuse("it names one file twice, or files of different folders");
            }
            continue;
        }
        if m.source == m.destination {
            return refuse("the source and destination are the same");
        }
        if m.source.parent() != Some(parents.0.as_path())
            || m.destination.parent() != Some(parents.1.as_path())
            || m.source.file_name() != m.destination.file_name()
        {
            return refuse("its files do not all move between the same two folders, unrenamed");
        }
        if members[..i].iter().any(|other| other.source == m.source) {
            return refuse("it names one file twice");
        }
    }
    let (steps, pnr, retired) = match &plan.kind {
        PlanKind::Relocate => forward(plan.strategy, &members, sroot, droot, &plan.txn_id)?,
        PlanKind::Undo { of_txn, .. } => {
            // The retained originals are exactly where that relocation put
            // them.
            let retired = forward(plan.strategy, &members, sroot, droot, of_txn)?.2;
            let (s, p) = undo(
                plan.strategy,
                &members,
                &retired,
                sroot,
                droot,
                &plan.txn_id,
            )?;
            (s, p, retired)
        }
        PlanKind::Release { of_txn, .. } => {
            if plan.strategy != Strategy::CopyVerifyRetire {
                return refuse("only a move between drives keeps originals");
            }
            let retired = forward(plan.strategy, &members, sroot, droot, of_txn)?.2;
            let (s, p) = release(&members, &retired, sroot)?;
            (s, p, retired)
        }
    };
    if plan.steps != steps {
        return refuse("its steps differ");
    }
    if plan.point_of_no_return != pnr {
        return refuse("its point of no return differs");
    }
    if plan.members().map(|m| m.retired_path.cloned()).ne(retired) {
        return refuse("its retained-original path differs");
    }
    Ok(())
}
