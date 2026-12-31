//! Cleanup planning, cached inspection, and guarded worktree/workspace/branch removal.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::domain::{AgentHost, Dispatch, DomainState, TaskScope};

use super::super::{
    check::project_there, launcher::launcher_key, pr, rex, route::owned_elsewhere, DispatchHost,
    HostKind, HostPlatform,
};
use super::{
    removal::{
        partly_removed, refuse_new_work, remove_marked_worktree, remove_windows_worktree,
        RemovalState,
    },
    BranchCleanup, BranchDeletion, BranchRetentionReason, CleanupError, CleanupInspection,
    CleanupPreview, CleanupRefs, CleanupResult, WorkspaceCleanup, WorkspaceClosed, WorktreeCleanup,
};

/// The board card's preview: cached refs only, so it opens without a network round trip.
pub fn inspect_cleanup_cached_with_host(
    state: &DomainState,
    id: Uuid,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupPreview, CleanupError> {
    let plan = cleanup_plan(state, id, CleanupRefs::Cached)?;
    inspect_planned(&plan, host_kind, host)
}

/// [`inspect_cleanup_cached_with_host`] on the event loop, for a dispatch whose worktree was gone
/// when its card opened: `None` unless it still is.
///
/// Whether something of a recorded Rex pane is still open takes a look at every Rex session. That
/// is not asked here: it counts as open, for a close off the event loop that finds out.
pub fn inspect_still_missing(
    state: &DomainState,
    id: Uuid,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Option<CleanupPreview> {
    let plan = cleanup_plan(state, id, CleanupRefs::Cached).ok()?;
    let record = &plan.record;
    if owned_elsewhere(record, host_kind) {
        return None;
    }
    let is_pane =
        record.env.is_none() && record.host == AgentHost::Rex && rex::names_pane(&record.session);
    // Without a host, an inspection asks none what is open.
    let asked = match is_pane {
        true => HostKind::Standalone,
        false => host_kind,
    };
    let mut preview = inspect_planned(&plan, asked, host).ok()?;
    preview.inspection.workspace_exists |= is_pane && host_kind.is_hosted();
    (!preview.inspection.worktree_exists).then_some(preview)
}

/// One dispatch a cleanup will remove, captured from the domain so the host work can run
/// without it (on the board, off the event loop).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupPlanRow {
    pub task_id: Uuid,
    pub number: u64,
    pub title: String,
    pub project: PathBuf,
    pub record: Dispatch,
    pub refs: CleanupRefs,
    /// The commit of the branch that tsk just merged on this machine, which confirms the merge
    /// also when a squash or a rebase leaves no ancestry.
    pub merged_tip: Option<String>,
}

/// Capture the task's live dispatch for cleanup, refusing what cleanup never touches.
pub fn cleanup_plan(
    state: &DomainState,
    id: Uuid,
    refs: CleanupRefs,
) -> Result<CleanupPlanRow, CleanupError> {
    let task = state.get(id).ok_or(CleanupError::UnknownTask)?;
    let number = task.number.ok_or(CleanupError::UnknownTask)?;
    let record = task.dispatch.clone().ok_or(CleanupError::NotDispatched)?;
    if record.cleaned {
        return Err(CleanupError::AlreadyCleaned);
    }
    if task.scope == TaskScope::Global {
        return Err(CleanupError::NotDispatched);
    }
    // Where the dispatch ran, wherever the task was sent since.
    let project = match (&record.env, &task.scope) {
        (Some(env), scope) => project_there(state, scope, env).map_err(CleanupError::Host)?,
        (None, scope) => state
            .checkout_for(scope, None)
            .map(PathBuf::from)
            .ok_or(CleanupError::WorktreeMismatch)?,
    };
    Ok(CleanupPlanRow {
        task_id: id,
        number,
        title: task.title.clone(),
        project,
        record,
        refs,
        merged_tip: None,
    })
}

/// Inspect one planned dispatch for its cleanup card: what [`inspect_cleanup_cached_with_host`]
/// does after planning, from owned data, so it can run off the event loop.
pub fn inspect_planned(
    plan: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupPreview, CleanupError> {
    host.router()
        .on(plan.record.env.as_ref(), host, host_kind)
        .inspect_cleanup(plan)
}

/// [`inspect_planned`] for a dispatch on this machine.
pub(in crate::dispatch) fn inspect_here(
    plan: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupPreview, CleanupError> {
    let (project, record) = (&plan.project, &plan.record);
    if owned_elsewhere(record, host_kind) {
        return Err(CleanupError::OtherHost(record.host));
    }
    // A removal tsk started and never saw finish (tsk exited, or git stopped midway) left
    // deleted files that would otherwise read as uncommitted work, forever.
    if let Some(RemovalState::Partial { registered }) = host
        .interrupted_removal(project, Path::new(&record.worktree), &record.session)
        .map_err(CleanupError::Host)?
    {
        return Err(partly_removed(record, registered));
    }
    let mut inspection = if plan.refs != CleanupRefs::Fetch {
        host.inspect_cleanup_cached(project, record, host_kind)
    } else {
        host.inspect_cleanup(project, record, host_kind)
    }
    .map_err(CleanupError::Host)?;
    if !inspection.target_matches {
        return Err(CleanupError::WorktreeMismatch);
    }
    // Records dispatched before exact base tracking have no `base_ref`. They may still be
    // cleaned, but the branch is always retained because no safe ancestry target is known.
    if record.base_ref.is_none() {
        inspection.branch_merged = false;
        inspection.base_available = false;
    }
    Ok(CleanupPreview {
        number: plan.number,
        title: plan.title.clone(),
        project: project.clone(),
        record: record.clone(),
        inspection,
    })
}

/// Remove a dispatched worktree under the shared cleanup guardrails.
///
/// Domain state changes only after all requested host work succeeds. A missing worktree is a
/// successful convergence case and retains its branch.
pub fn clean_with_host(
    state: &mut DomainState,
    id: Uuid,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupResult, CleanupError> {
    let plan = cleanup_plan(state, id, CleanupRefs::Fetch)?;
    let result = clean_planned_with_host(&plan, host_kind, host)?;
    state
        .record_dispatch_cleaned(id, result.outcome())
        .map_err(|error| CleanupError::Store(error.to_string()))?;
    Ok(result)
}

/// The host half of a cleanup: inspect, then remove the worktree and, when confirmed merged,
/// the branch. Touches no domain state; the caller records the dispatch cleaned on success.
///
/// A machine that is out of reach fails it, so a dispatch there stays as it is.
pub fn clean_planned_with_host(
    plan: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupResult, CleanupError> {
    host.router()
        .on(plan.record.env.as_ref(), host, host_kind)
        .clean(plan)
}

/// [`clean_planned_with_host`] for a dispatch on this machine.
pub(in crate::dispatch) fn clean_here(
    plan: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupResult, CleanupError> {
    let preview = inspect_here(plan, host_kind, host)?;
    if preview.inspection.in_place {
        return clean_in_place(plan, preview, host_kind, host);
    }
    if preview.inspection.dirty {
        return Err(CleanupError::DirtyWorktree);
    }

    // The branch a PR merged into when it was not the recorded base.
    let mut merged_into = None;
    // Why the workspace stayed open, or what did beside it.
    let mut left_open = None;
    let (worktree, deletion, workspace) = if preview.inspection.worktree_exists {
        let workspace_removed = host_kind.is_hosted() && preview.inspection.workspace_exists;
        let windows = host.platform() == HostPlatform::Windows;
        let herdr_removes = workspace_removed
            && !windows
            && !host.launches_as_command()
            && !host
                .shares_workspace(&preview.record, preview.number)
                .map_err(CleanupError::Host)?;
        // Rex has no worktree of its own to remove, a Herdr workspace that others share stays open, and on
        // Windows a running agent holds its files: close first, so no agent runs in the checkout, then
        // remove it with git, which refuses uncommitted work.
        let closed = match workspace_removed && !herdr_removes {
            true => host
                .close_task_workspace(&preview.record, preview.number)
                .map_err(CleanupError::Host)?,
            false => WorkspaceClosed::whole(),
        };
        if windows {
            remove_windows_worktree(host, &preview)?;
        } else if herdr_removes {
            // Herdr closes the workspace and removes its worktree in one call, so this is the
            // last look at what the agent wrote since the inspection.
            refuse_new_work(host, &preview)?;
            host.remove_host_worktree(&preview.record.session)
                .map_err(CleanupError::Host)?;
        } else {
            remove_marked_worktree(host, &preview)?;
        }
        let deletion = match preview.inspection.here.gone {
            true => None,
            false => Some(match merge_proof(plan, &preview, host) {
                Ok(proof) => delete_merged(&preview, &proof, host)?,
                Err((reason, into)) => {
                    merged_into = into;
                    BranchDeletion::Kept(reason)
                }
            }),
        };
        let workspace = if workspace_removed {
            let outcome = closed.outcome();
            left_open = closed.left;
            outcome
        } else {
            untouched_workspace(host_kind, &preview.inspection)
        };
        (WorktreeCleanup::Removed, deletion, workspace)
    } else {
        let workspace = if host_kind.is_hosted() && preview.inspection.workspace_exists {
            let (workspace, warning) =
                close_orphaned_workspace(host, &preview.record, preview.number);
            left_open = warning;
            workspace
        } else {
            untouched_workspace(host_kind, &preview.inspection)
        };
        (
            WorktreeCleanup::Missing,
            (!preview.inspection.here.gone)
                .then_some(BranchDeletion::Kept(BranchRetentionReason::MissingWorktree)),
            workspace,
        )
    };
    host.remove_launcher(&launcher_key(&preview.record));
    // A Rex launcher is written under the worktree's provisional id before its tab exists;
    // it is still there when the tab opened but the launcher never reached its own `rm`.
    if preview.record.host == AgentHost::Rex {
        host.remove_launcher(&rex::pending_id(Path::new(&preview.record.worktree)));
    }
    host.mark_removal(&preview.record.session, false);
    let (branch, branch_reason) = branch_outcome(deletion);
    let remote = named_remote(&preview, branch_reason, merged_into);
    Ok(CleanupResult {
        warning: preview.inspection.warning,
        workspace_warning: left_open,
        branch_reason,
        remote,
        number: preview.number,
        title: preview.title,
        worktree_path: preview.record.worktree,
        branch_name: preview.record.branch,
        base: preview.record.base,
        workspace_id: preview.record.session,
        worktree,
        branch,
        workspace,
    })
}

/// What confirms that a branch is merged, so that it may be deleted.
enum MergeProof {
    /// It is an ancestor of this ref.
    Into(String),
    /// It was merged at this very commit.
    At(String),
}

/// Whether the branch is known to be merged, or why it stays. The second value of a refusal is the
/// branch that its pull request was merged into instead.
fn merge_proof(
    plan: &CleanupPlanRow,
    preview: &CleanupPreview,
    host: &mut impl DispatchHost,
) -> Result<MergeProof, (BranchRetentionReason, Option<String>)> {
    let inspection = &preview.inspection;
    if let Some(tip) = &plan.merged_tip {
        return Ok(MergeProof::At(tip.clone()));
    }
    let Some(base) = &preview.record.base_ref else {
        return Err((BranchRetentionReason::NoRecordedBase, None));
    };
    if plan.refs == CleanupRefs::Unconfirmed {
        return Err((BranchRetentionReason::MergeCheckUnfinished, None));
    }
    if plan.refs == CleanupRefs::Offline || inspection.unreachable_remote.is_some() {
        return Err((BranchRetentionReason::RemoteUnreachable, None));
    }
    if !inspection.base_available {
        return Err((BranchRetentionReason::BaseUnavailable, None));
    }
    if inspection.branch_merged {
        return Ok(MergeProof::Into(base.clone()));
    }
    // Merged here and not pushed yet, when the recorded base is a remote's.
    if let Some(base) = inspection.here.base.as_ref().filter(|base| base.has_branch) {
        return Ok(MergeProof::Into(format!("refs/heads/{}", base.name)));
    }
    pr::pr_merged_tip(host, &preview.project, &preview.record).map(MergeProof::At)
}

fn delete_merged(
    preview: &CleanupPreview,
    proof: &MergeProof,
    host: &mut impl DispatchHost,
) -> Result<BranchDeletion, CleanupError> {
    let (project, branch) = (&preview.project, &preview.record.branch);
    match proof {
        MergeProof::Into(base) => host.delete_merged_branch(project, branch, base),
        MergeProof::At(tip) => host.delete_branch_at_tip(project, branch, tip),
    }
    .map_err(CleanupError::Host)
}

/// `None` is a branch that was deleted before.
fn branch_outcome(
    deletion: Option<BranchDeletion>,
) -> (BranchCleanup, Option<BranchRetentionReason>) {
    match deletion {
        None => (BranchCleanup::Gone, None),
        Some(BranchDeletion::Removed) => (BranchCleanup::Removed, None),
        Some(BranchDeletion::Kept(reason)) => (BranchCleanup::Kept, Some(reason)),
    }
}

/// The remote or branch that the message of `reason` names.
fn named_remote(
    preview: &CleanupPreview,
    reason: Option<BranchRetentionReason>,
    merged_into: Option<String>,
) -> Option<String> {
    match reason {
        Some(BranchRetentionReason::RemoteUnreachable) => preview
            .inspection
            .unreachable_remote
            .clone()
            .or_else(|| preview.record.base_remote.clone()),
        Some(BranchRetentionReason::PrMergedIntoOtherBase) => merged_into,
        _ => None,
    }
}

/// Clean a dispatch that worked in the project's own folder: close its workspace, and when the
/// branch is merged, switch the folder back to the base and delete the branch. With uncommitted
/// changes the folder stays as it is.
fn clean_in_place(
    plan: &CleanupPlanRow,
    preview: CleanupPreview,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupResult, CleanupError> {
    let (workspace, left_open) = if host_kind.is_hosted() && preview.inspection.workspace_exists {
        let closed = host
            .close_task_workspace(&preview.record, preview.number)
            .map_err(CleanupError::Host)?;
        (closed.outcome(), closed.left)
    } else {
        (untouched_workspace(host_kind, &preview.inspection), None)
    };
    let mut merged_into = None;
    let mut not_switched = None;
    let deletion = if preview.inspection.here.gone {
        None
    } else if preview.inspection.dirty {
        Some(BranchDeletion::Kept(BranchRetentionReason::InPlace))
    } else {
        Some(match merge_proof(plan, &preview, host) {
            Ok(proof) => match host.leave_for_base(&preview.project, &preview.record) {
                Ok(()) => delete_merged(&preview, &proof, host)?,
                Err(reason) => {
                    not_switched = Some(reason);
                    BranchDeletion::Kept(BranchRetentionReason::InPlace)
                }
            },
            Err((reason, into)) => {
                merged_into = into;
                BranchDeletion::Kept(reason)
            }
        })
    };
    host.remove_launcher(&launcher_key(&preview.record));
    let (branch, branch_reason) = branch_outcome(deletion);
    let remote = named_remote(&preview, branch_reason, merged_into);
    Ok(CleanupResult {
        warning: join_warnings(preview.inspection.warning, not_switched),
        workspace_warning: left_open,
        branch_reason,
        remote,
        number: preview.number,
        title: preview.title,
        worktree_path: preview.record.worktree,
        branch_name: preview.record.branch,
        base: preview.record.base,
        workspace_id: preview.record.session,
        worktree: WorktreeCleanup::InPlace,
        branch,
        workspace,
    })
}

/// The outcome for a workspace this cleanup did not close: inside Herdr, one the inspection
/// did not find was already closed; outside a host, tsk never looks, so it is kept.
pub fn untouched_workspace(
    host_kind: HostKind,
    inspection: &CleanupInspection,
) -> WorkspaceCleanup {
    if host_kind.is_hosted() && !inspection.workspace_exists {
        WorkspaceCleanup::Missing
    } else {
        WorkspaceCleanup::Kept
    }
}

/// Close the recorded workspace of a dispatch whose worktree was already gone, which the
/// inspection found still open: with no checkout left, `herdr worktree remove` cannot close
/// it. A refused close keeps the workspace and says why; the cleanup converges anyway. A pane that
/// turns out to be gone reads as missing.
pub fn close_orphaned_workspace(
    host: &mut impl DispatchHost,
    record: &Dispatch,
    number: u64,
) -> (WorkspaceCleanup, Option<String>) {
    let workspace_id = &record.session;
    let closed = host
        .router()
        .on(record.env.as_ref(), host, HostKind::of(record.host))
        .close_workspace(record, number);
    match closed {
        Ok(closed) => (closed.outcome(), closed.left),
        Err(error) => (
            WorkspaceCleanup::Kept,
            Some(format!(
                "could not close {} {workspace_id}: {error}",
                AgentHost::noun_of(workspace_id)
            )),
        ),
    }
}

/// Both warnings a cleanup has to show, in one line.
pub fn join_warnings(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first}; {second}")),
        (first, second) => first.or(second),
    }
}
