//! A task's branch in the project's own folder, for a dispatch without a worktree.
//!
//! One agent works in a repository's folder at a time, and nothing here touches uncommitted work:
//! a switch refuses before it starts.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::domain::{AgentHost, Dispatch, DomainState, HumanStatus};
use crate::git_base::{git_process_output, git_process_output_outliving_tsk};
use crate::store::{StoreError, TaskStore};

use super::super::{
    claim, naming::agent_prefix_of_branch, rex, LaunchStage, PaneAgent, RootPaneError,
};
use super::git::{canonical_cleanup_path, cleanup_query, commit_of, same_path, worktree_status};
use super::{herdr::command_failure, SystemDispatchHost, REMOVAL_TIMEOUT};

/// How long the agent of a task that is done may take to end: a done starts what waited for it in
/// the same moment that its cleanup closes the tab.
const CLOSING: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

/// Whether `worktree`, as a dispatch records it, is the folder of `project` itself.
pub(in crate::dispatch) fn is_project_folder(project: &Path, worktree: &Path) -> bool {
    if project == worktree {
        return true;
    }
    match (
        canonical_cleanup_path(project),
        canonical_cleanup_path(worktree),
    ) {
        (Ok(project), Ok(worktree)) => same_path(&project, &worktree),
        _ => false,
    }
}

/// The root of the checkout that `directory` is in, which a switch changes as a whole.
pub(super) fn checkout_root(directory: &Path) -> Option<PathBuf> {
    let root = git_process_output(directory, &["rev-parse", "--show-toplevel"]).ok()?;
    let path = String::from_utf8_lossy(&root.stdout).trim().to_string();
    let found = root.status.success() && !path.is_empty();
    found.then(|| canonical_cleanup_path(Path::new(&path)).ok())?
}

/// Whether `record` works on this machine in the checkout `root`. Git is asked only for a path in
/// it, which may be a worktree of its own there.
fn works_in(root: &Path, record: &Dispatch) -> bool {
    let folder = Path::new(&record.worktree);
    record.env.is_none()
        && canonical_cleanup_path(folder).is_ok_and(|folder| folder.starts_with(root))
        && checkout_root(folder).is_some_and(|found| same_path(&found, root))
}

/// `path` as Git lists it, for a dispatch in `project`'s own folder: that may lie below the root.
pub(super) fn listed_root(project: &Path, path: &Path) -> Option<PathBuf> {
    is_project_folder(project, path).then(|| checkout_root(project))?
}

/// What a message calls the task `number`.
pub(super) fn task_name(number: Option<u64>) -> String {
    number.map_or("another task".into(), |number| format!("T{number}"))
}

impl SystemDispatchHost {
    pub(super) fn check_out_branch_impl(
        &mut self,
        project: &Path,
        task: Uuid,
        branch: &str,
        from: Option<&str>,
    ) -> Result<Option<String>, String> {
        self.refuse_held(project, task)?;
        // A merge or a cleanup may be about to switch the same folder.
        let root = checkout_root(project).ok_or("git cannot name the project's checkout")?;
        let _held = self.hold_repository(&root)?;
        let head = head(project)?;
        if head == Head::Branch(branch.into()) {
            return Ok(None);
        }
        refuse_changes(project, "or put a line !worktree in the task's notes")?;
        let previous = match head {
            Head::Branch(name) => name,
            Head::Commit(commit) => {
                refuse_unnamed_commits(project, &commit)?;
                commit
            }
        };
        let there = commit_of(project, &format!("refs/heads/{branch}"))?.is_some();
        match (there, from) {
            (true, _) => switch(project, &[branch], branch)?,
            (false, Some(from)) => switch(project, &["--no-track", "-c", branch, from], branch)?,
            (false, None) => return Err(format!("the branch {branch} is gone")),
        }
        Ok(Some(previous))
    }

    /// The board as the store has it now, empty when there is none.
    pub(super) fn board_now(&self) -> Result<DomainState, String> {
        match TaskStore::new(&self.state_dir).load() {
            Ok(board) => Ok(board),
            Err(StoreError::Missing { .. }) => Ok(DomainState::default()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Refuse while another task than `task` works in the checkout `project` is in.
    fn refuse_held(&mut self, project: &Path, task: Uuid) -> Result<(), String> {
        let root = checkout_root(project).ok_or("git cannot name the project's checkout")?;
        let asked = Instant::now();
        while let Some((name, record)) = self.closing_there(project, &root, task)? {
            while self.agent_may_run(&record) {
                if asked.elapsed() >= CLOSING {
                    return Err(format!(
                        "the agent of {name} still runs in {}; close it, or run tsk clean {name}",
                        project.display()
                    ));
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            // The board may be another one after the wait.
        }
        Ok(())
    }

    /// Refuse while a task other than `task` works in the checkout `root` or launches there. Else
    /// one that is done or deleted and whose agent may not have ended yet, by name.
    fn closing_there(
        &mut self,
        project: &Path,
        root: &Path,
        task: Uuid,
    ) -> Result<Option<(String, Dispatch)>, String> {
        // The notes first: a launch is on the board before its note goes.
        let launching = claim::others_launching(&self.state_dir, task)?;
        let board = self.board_now()?;
        let name = |id: Uuid| task_name(board.get(id).and_then(|task| task.number));
        for (id, running, note) in launching {
            let Some(note) = note.filter(|note| works_in(root, &note.record)) else {
                continue;
            };
            // One that stopped before its agent holds nothing but the branch it is on.
            let on_it = || head(project) == Ok(Head::Branch(note.record.branch.clone()));
            if running || note.stage == LaunchStage::Launching || on_it() {
                return Err(format!(
                    "a launch of {0} is under way or was interrupted in {1}; dispatch {0} again \
                     or run tsk clean {0}",
                    name(id),
                    project.display()
                ));
            }
        }
        for other in board.tasks().iter().filter(|other| other.id != task) {
            let record = other.dispatch.as_ref().filter(|record| !record.cleaned);
            let Some(record) = record.filter(|record| works_in(root, record)) else {
                continue;
            };
            if !other.soft_deleted && other.status != HumanStatus::Done {
                return Err(format!(
                    "{} works in {}, and only one task can; finish it first, or put a line \
                     !worktree in this task's notes",
                    name(other.id),
                    project.display()
                ));
            }
            if self.agent_may_run(record) {
                return Ok(Some((name(other.id), record.clone())));
            }
        }
        Ok(None)
    }

    /// Whether the agent of `record` may still run. Only a host that says it is gone settles that.
    fn agent_may_run(&mut self, record: &Dispatch) -> bool {
        if self.kind.agent_host() != Some(record.host) {
            return true;
        }
        // Other agents may run beside it: only the task's own counts.
        let shares = record.host == AgentHost::Herdr || rex::names_pane(&record.session);
        let agent = match shares {
            true => agent_prefix_of_branch(&record.branch),
            false => None,
        };
        match self.find_agent_impl(record, agent.as_deref()) {
            Ok(found) => found.agent != PaneAgent::Absent,
            Err(RootPaneError::WorkspaceGone(_)) => false,
            Err(RootPaneError::Failed(_)) => true,
        }
    }
}

pub(super) fn leave_branch(project: &Path, branch: &str, previous: &str) -> Result<(), String> {
    if head(project)? != Head::Branch(branch.into()) {
        return Ok(());
    }
    refuse_changes(project, "then switch back yourself")?;
    match commit_of(project, &format!("refs/heads/{previous}"))? {
        Some(_) => switch(project, &[previous], previous),
        None => switch(project, &["--detach", previous], previous),
    }
}

/// Refuse to look at the work of `record` in a repository's own folder while another branch is
/// checked out there. In a worktree the agent may have switched: that is its work all the same.
pub(super) fn confirm_branch(record: &Dispatch) -> Result<(), String> {
    let folder = Path::new(&record.worktree);
    let dirs = git_process_output(folder, &["rev-parse", "--git-dir", "--git-common-dir"])?;
    let dirs = String::from_utf8_lossy(&dirs.stdout).into_owned();
    let mut dirs = dirs.lines().map(|dir| folder.join(dir).canonicalize().ok());
    let own_folder = matches!((dirs.next(), dirs.next()), (Some(a), Some(b)) if a == b);
    if !own_folder || head(folder)? == Head::Branch(record.branch.clone()) {
        return Ok(());
    }
    Err(format!(
        "{} has another branch checked out than {}; switch to it first",
        folder.display(),
        record.branch
    ))
}

/// The uncommitted files of a dispatch that worked in `project`, while its branch is still checked
/// out: later they are somebody else's. `None` when git cannot say.
pub(super) fn uncommitted(project: &Path, branch: &str) -> Option<Vec<u8>> {
    match head(project).ok()? == Head::Branch(branch.into()) {
        true => worktree_status(project).ok(),
        false => Some(Vec::new()),
    }
}

/// Commits that no branch and no tag has would be lost from sight.
pub(super) fn refuse_unnamed_commits(project: &Path, commit: &str) -> Result<(), String> {
    let named = cleanup_query(
        project,
        &["for-each-ref", "--count=1", "--contains", commit],
    )?;
    if named.status.success() && !named.stdout.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} is at commit {}, which is on no branch; make a branch of it first",
        project.display(),
        commit.get(..7).unwrap_or(commit)
    ))
}

fn refuse_changes(project: &Path, otherwise: &str) -> Result<(), String> {
    if worktree_status(project)?.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} has uncommitted changes; commit or stash them, {otherwise}",
        project.display()
    ))
}

/// What is checked out.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Head {
    Branch(String),
    Commit(String),
}

pub(super) fn head(project: &Path) -> Result<Head, String> {
    // The whole name: a short one is another when a tag is called the same.
    let head = git_process_output(project, &["symbolic-ref", "--quiet", "HEAD"])?;
    match head.status.code() {
        Some(0) => {
            let name = String::from_utf8_lossy(&head.stdout).trim().to_string();
            let branch = name.strip_prefix("refs/heads/").unwrap_or(&name);
            Ok(Head::Branch(branch.into()))
        }
        Some(1) => Ok(Head::Commit(
            commit_of(project, "HEAD")?.ok_or("the repository has no commit yet")?,
        )),
        _ => Err(command_failure("git symbolic-ref", &head)),
    }
}

/// Switch to `target`. It may write many files, so it finishes even when tsk exits meanwhile.
/// Git would replace a file that it ignores without a word, such as a local `.env`.
pub(super) fn switch(project: &Path, args: &[&str], target: &str) -> Result<(), String> {
    let args = [&["switch", "--no-overwrite-ignore"], args].concat();
    let output = git_process_output_outliving_tsk(project, &args, REMOVAL_TIMEOUT, &mut |_| {})?;
    if output.status.success() {
        return Ok(());
    }
    // Git answers with the status of the `post-checkout` hook, which runs once it has switched.
    match head(project)? {
        Head::Branch(name) | Head::Commit(name) if name == target => Ok(()),
        _ => Err(command_failure("git switch", &output)),
    }
}
