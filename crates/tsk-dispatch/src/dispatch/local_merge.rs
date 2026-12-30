//! Merging a task's branch into its base on this machine, for a task without a pull request:
//! what the card and the CLI need to know beforehand, and what came of it.

use serde::{Deserialize, Serialize};

use super::pr::{
    merge_row, record_base_branch, MergeError, MergeOutcome, MergeRow, PrLookup, PrState,
};
use super::{DispatchHost, PrLookupError};
use crate::agents::MergeMethod;
use crate::domain::Dispatch;

/// A dispatch's branch in the repository it was made in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchHere {
    /// The branch is deleted already.
    pub gone: bool,
    /// Its commit: a merge here is of this one alone.
    pub tip: Option<String>,
    /// The project's own folder has the branch checked out.
    pub checked_out: bool,
    /// The recorded base as a local branch, when there is one.
    pub base: Option<BaseHere>,
}

/// The local branch a merge on this machine goes into.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseHere {
    pub name: String,
    /// It has every commit of the task's branch.
    pub has_branch: bool,
    /// Where it stands against its remote, when it has one.
    pub ahead: Option<Ahead>,
}

/// How many commits a branch has that its remote does not know.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ahead {
    /// `origin/main`.
    pub upstream: String,
    pub commits: u64,
}

impl Ahead {
    /// `main is 2 commits ahead of origin/main`.
    pub fn line(&self, base: &str) -> String {
        let upstream = &self.upstream;
        match self.commits {
            0 => format!("{base} is not ahead of {upstream}"),
            1 => format!("{base} is 1 commit ahead of {upstream}"),
            commits => format!("{base} is {commits} commits ahead of {upstream}"),
        }
    }
}

impl BranchHere {
    /// The local base has all of the branch: deleting it loses nothing.
    pub fn merged(&self) -> bool {
        self.base.as_ref().is_some_and(|base| base.has_branch)
    }
}

/// A branch to merge on this machine: only while it is still at `tip`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPick {
    pub tip: String,
    /// The task's title, for the commit.
    pub title: String,
}

/// A merge made on this machine. Nothing was pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalMerge {
    pub base: String,
    pub method: MergeMethod,
    /// The commit of the task's branch that was merged.
    pub tip: String,
    pub ahead: Option<Ahead>,
}

/// What merging a task did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskMerge {
    PullRequest(MergeOutcome),
    Here(LocalMerge),
}

impl TaskMerge {
    /// The commit that a merge here took in: cleanup deletes the branch at this one.
    pub fn tip_merged_here(&self) -> Option<&str> {
        match self {
            Self::PullRequest(_) => None,
            Self::Here(merge) => Some(&merge.tip),
        }
    }
}

/// The local branch that stands for the recorded base: `main` for `refs/remotes/origin/main`.
pub fn local_base(record: &Dispatch) -> Option<String> {
    record.base_ref.as_ref()?;
    record_base_branch(record)
}

/// No pull request can be merged for the branch, so a merge here is the way. An open one into
/// another base is left alone, and so is a branch that nobody can look up.
pub fn without_pull_request(lookup: &PrLookup) -> bool {
    match lookup {
        Ok(None) | Err(PrLookupError::Missing | PrLookupError::NoGithubRemote) => true,
        Ok(Some(pr)) => pr.state == PrState::Closed,
        Err(PrLookupError::NotLoggedIn | PrLookupError::Failed(_)) => false,
    }
}

/// Merge one task: its pull request, or its branch on this machine when the row says so.
pub fn merge_task(
    host: &mut impl DispatchHost,
    row: &MergeRow,
    method: MergeMethod,
) -> Result<TaskMerge, MergeError> {
    let Some(pick) = &row.local else {
        return merge_row(host, row, method).map(TaskMerge::PullRequest);
    };
    if row.record.env.is_some() {
        return Err(MergeError::Failed(
            "a task on another machine merges only by its pull request".into(),
        ));
    }
    host.merge_locally(&row.project, &row.record, pick, method)
        .map(TaskMerge::Here)
        .map_err(MergeError::Failed)
}
