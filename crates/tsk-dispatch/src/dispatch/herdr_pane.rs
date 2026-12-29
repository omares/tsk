//! An agent that runs in one pane of a Herdr workspace it shares (`placement = "split"`).
//!
//! Such a dispatch is recorded as `<workspace>/<pane>`. Herdr makes no worktree for it: git does, and
//! removes it again. Only the panes that carry the task's names are the task's. The workspace is
//! never closed for it, and a list of its panes without the agent's says that the agent is gone.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

use super::{
    reply::path_within,
    review::is_review_of,
    rex::{self, Closing},
    system::herdr::{
        herdr_close_pane, herdr_label_pane_with, herdr_pane_list, herdr_split_right,
        pane_agent_outcome, HERDR_CALL_TIMEOUT, HERDR_LABEL_TIMEOUT,
    },
    PaneAgent, RootPaneError, WorkspaceClosed,
};

/// Leads a workspace id whose pane has not opened yet, with the worktree behind it.
const PENDING_PREFIX: &str = "herdr-pending:";

/// Where in Herdr tsk runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HerdrHere {
    /// `HERDR_WORKSPACE_ID`.
    pub workspace: Option<String>,
    /// `HERDR_PANE_ID`.
    pub pane: Option<String>,
}

impl HerdrHere {
    /// The workspace and pane that another pane can open beside.
    pub(super) fn place(&self) -> Option<(&str, &str)> {
        self.workspace.as_deref().zip(self.pane.as_deref())
    }
}

/// The provisional id of the pane for `worktree`, until it opens.
pub(super) fn pending_id(worktree: &Path) -> String {
    format!("{PENDING_PREFIX}{}", worktree.display())
}

/// Whether a recorded workspace id is one pane, open or still to open.
pub(super) fn names_pane(session: &str) -> bool {
    session.starts_with(PENDING_PREFIX) || recorded(session).is_some()
}

/// The workspace and pane that `session` names.
fn recorded(session: &str) -> Option<(&str, &str)> {
    if rex::is_session_id(session) || session.starts_with(PENDING_PREFIX) {
        return None;
    }
    session.split_once('/')
}

/// What a dispatch recorded as `session` is recorded as once its agent runs in `pane`.
pub(super) fn record_id(session: &str, pane: &str) -> String {
    match recorded(session) {
        Some((workspace, _)) => format!("{workspace}/{pane}"),
        None => session.to_string(),
    }
}

/// The workspace to list for `session`, which may be a plain one.
pub(super) fn workspace_of(session: &str) -> &str {
    recorded(session).map_or(session, |(workspace, _)| workspace)
}

/// One pane of a `herdr pane list` answer.
struct Pane<'a> {
    id: &'a str,
    label: Option<&'a str>,
    cwds: [Option<&'a str>; 2],
}

impl Pane<'_> {
    fn runs_in(&self, worktree: &Path) -> bool {
        self.cwds.into_iter().flatten().any(|cwd| {
            // A worktree that is gone resolves nowhere: its path is all there is to compare.
            Path::new(cwd).starts_with(worktree) || path_within(Path::new(cwd), worktree)
        })
    }

    fn is_review_of(&self, number: u64) -> bool {
        self.label.is_some_and(|label| is_review_of(label, number))
    }
}

/// Leave out of `list` what runs outside `worktree`: another board's task may have the same number.
pub(super) fn keep_panes_in(list: &mut Value, worktree: &Path) {
    let listed = list.pointer_mut("/result/panes");
    if let Some(listed) = listed.and_then(Value::as_array_mut) {
        listed.retain(|pane| read_pane(pane).is_some_and(|pane| pane.runs_in(worktree)));
    }
}

fn read_pane(pane: &Value) -> Option<Pane<'_>> {
    let text = |field: &str| {
        let text = pane.get(field).and_then(Value::as_str);
        text.filter(|text| !text.is_empty())
    };
    Some(Pane {
        id: text("pane_id")?,
        label: text("label"),
        cwds: [text("cwd"), text("foreground_cwd")],
    })
}

fn panes(list: &Value) -> Result<Vec<Pane<'_>>, String> {
    let listed = list.pointer("/result/panes").and_then(Value::as_array);
    let listed = listed.ok_or("herdr listed no panes")?;
    Ok(listed.iter().filter_map(read_pane).collect())
}

/// The agent that a recorded pane is looked up for.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Wanted<'a> {
    /// Its name, where it is known.
    pub agent: Option<&'a str>,
    /// Its task, where the name does not say.
    pub number: Option<u64>,
    /// Where it works. Without it, only the recorded pane itself can be found.
    pub worktree: Option<&'a Path>,
}

/// The pane of the agent recorded as `session`, with its label. [`RootPaneError::WorkspaceGone`] when
/// Herdr lists none: the workspace is not the agent's, so the pane is all that counts.
pub(super) fn find(
    program: &Path,
    session: &str,
    wanted: Wanted<'_>,
) -> Result<(String, Option<String>), RootPaneError> {
    let gone = || RootPaneError::WorkspaceGone(format!("herdr pane {session} is gone"));
    let (workspace, recorded) = recorded(session).ok_or_else(gone)?;
    let list = herdr_pane_list(program, workspace)?;
    let panes = panes(&list)?;
    match agent_pane(program, &panes, recorded, wanted)? {
        Some(pane) => Ok((pane.id.to_string(), pane.label.map(str::to_string))),
        None => Err(gone()),
    }
}

/// Herdr may give the id of a closed pane to another one, so the recorded id alone proves nothing: the
/// pane has a name of the task's agent, or the agent in it does. Two boards may both have a task of
/// that number, so under another id it has to work in the worktree too.
fn agent_pane<'a>(
    program: &Path,
    panes: &'a [Pane<'a>],
    recorded: &str,
    wanted: Wanted<'_>,
) -> Result<Option<&'a Pane<'a>>, String> {
    let number = wanted.number.map(|number| number.to_string());
    let number = wanted.agent.and_then(rex::agent_task).or(number.as_deref());
    let is_named = |label: &str| match number {
        Some(number) => rex::agent_task(label) == Some(number),
        None => rex::is_agent_label(label),
    };
    let labelled = panes
        .iter()
        .filter(|pane| pane.label.is_some_and(is_named))
        .filter(|pane| {
            pane.id == recorded
                || wanted
                    .worktree
                    .is_some_and(|worktree| pane.runs_in(worktree))
        })
        .max_by_key(|pane| (pane.label == wanted.agent, pane.id == recorded));
    if labelled.is_some() {
        return Ok(labelled);
    }
    let renamed = panes
        .iter()
        .find(|pane| pane.id == recorded)
        .filter(|pane| pane.label.and_then(rex::labelled_task).is_none());
    let Some(pane) = renamed else {
        return Ok(None);
    };
    let output = crate::process::output(
        Command::new(program).args(["agent", "get", pane.id]),
        "herdr",
        HERDR_CALL_TIMEOUT,
    )?;
    let agent = pane_agent_outcome(output.status.success(), &output.stdout, &output.stderr)?;
    let is_it = matches!(agent, PaneAgent::Present { name: Some(name) } if is_named(&name));
    Ok(is_it.then_some(pane))
}

/// Open a pane for `agent` in `worktree`, a shell that waits for the launch line, and name it: its
/// recorded id and the pane. It opens beside `last`, the one that a batch opened before it, while
/// that is open, else beside the pane that tsk runs in.
pub(super) fn open(
    program: &Path,
    here: &HerdrHere,
    last: Option<&str>,
    agent: &str,
    worktree: &Path,
) -> Result<(String, String), String> {
    let (workspace, own) = here
        .place()
        .ok_or("tsk does not know which Herdr pane it runs in")?;
    let beside = last.filter(|last| {
        herdr_pane_list(program, workspace).is_ok_and(|list| {
            panes(&list).is_ok_and(|panes| panes.iter().any(|pane| pane.id == *last))
        })
    });
    let pane = herdr_split_right(program, beside.unwrap_or(own), worktree, false)?;
    // Before the agent starts: the name is what finds the pane again.
    if let Err(error) = herdr_label_pane_with(program, &pane, agent, HERDR_LABEL_TIMEOUT) {
        let _ = herdr_close_pane(program, &pane);
        return Err(error);
    }
    Ok((format!("{workspace}/{pane}"), pane))
}

/// Whether the agent of task `number` recorded as `session`, or one of its reviewers, still has a pane.
pub(super) fn is_open(
    program: &Path,
    session: &str,
    number: Option<u64>,
    worktree: &Path,
) -> Result<bool, String> {
    let Some((workspace, recorded)) = recorded(session) else {
        return Ok(false);
    };
    let Some(list) = listed(program, workspace)? else {
        return Ok(false);
    };
    let panes = panes(&list)?;
    if number.is_some_and(|number| reviewers(&panes, number, worktree).next().is_some()) {
        return Ok(true);
    }
    let wanted = Wanted {
        number,
        worktree: Some(worktree),
        ..Wanted::default()
    };
    Ok(agent_pane(program, &panes, recorded, wanted)?.is_some())
}

/// The panes of `workspace`, `None` when there is no such workspace.
fn listed(program: &Path, workspace: &str) -> Result<Option<Value>, String> {
    match herdr_pane_list(program, workspace) {
        Ok(list) => Ok(Some(list)),
        Err(RootPaneError::WorkspaceGone(_)) => Ok(None),
        Err(RootPaneError::Failed(reason)) => Err(reason),
    }
}

fn reviewers<'a>(
    panes: &'a [Pane<'a>],
    number: u64,
    worktree: &'a Path,
) -> impl Iterator<Item = &'a Pane<'a>> {
    let ours = move |pane: &&Pane| pane.is_review_of(number) && pane.runs_in(worktree);
    panes.iter().filter(ours)
}

/// Close the pane recorded as `session`, and the panes of the task's reviewers with a dispatch.
/// Nothing else in the workspace closes.
pub(super) fn close(
    program: &Path,
    session: &str,
    (number, worktree): (u64, &Path),
    closing: Closing,
) -> Result<WorkspaceClosed, String> {
    let mut done = WorkspaceClosed::default();
    let Some((workspace, recorded)) = recorded(session) else {
        return Ok(done);
    };
    let Some(list) = listed(program, workspace)? else {
        return Ok(done);
    };
    let panes = panes(&list)?;
    let wanted = Wanted {
        number: Some(number),
        worktree: Some(worktree),
        ..Wanted::default()
    };
    let agent = agent_pane(program, &panes, recorded, wanted)?;
    let lost = agent.is_none() && panes.iter().any(|pane| pane.id == recorded);
    if closing == Closing::Launch && lost {
        return Err(format!(
            "herdr pane {recorded} lost the name of its agent; close it yourself"
        ));
    }
    // The agent's own goes last: tsk may run in it.
    let reviewers = reviewers(&panes, number, worktree).filter(|_| closing == Closing::Dispatch);
    for pane in reviewers.chain(agent) {
        done.closed |= close_pane(program, workspace, pane.id)?;
    }
    Ok(done)
}

/// Close the panes of the reviewers of task `number` that outlived the pane recorded as `session`.
pub(super) fn close_reviewers(
    program: &Path,
    session: &str,
    (number, worktree): (u64, &Path),
) -> Result<(), String> {
    let Some((workspace, _)) = recorded(session) else {
        return Ok(());
    };
    let Some(list) = listed(program, workspace)? else {
        return Ok(());
    };
    for pane in reviewers(&panes(&list)?, number, worktree) {
        close_pane(program, workspace, pane.id)?;
    }
    Ok(())
}

/// Close `pane`: `false` when it was gone by then.
fn close_pane(program: &Path, workspace: &str, pane: &str) -> Result<bool, String> {
    let Err(error) = herdr_close_pane(program, pane) else {
        return Ok(true);
    };
    let list = listed(program, workspace)?;
    let open = match &list {
        Some(list) => panes(list)?.iter().any(|open| open.id == pane),
        None => false,
    };
    match open {
        true => Err(error),
        false => Ok(false),
    }
}

/// The names of the panes in the workspace of task `number` that are for another task: its agent
/// dispatched one from there with `placement = "split"`, or a board that runs there did.
pub(super) fn neighbours(
    program: &Path,
    workspace: &str,
    number: u64,
) -> Result<Vec<String>, String> {
    let Some(list) = listed(program, workspace)? else {
        return Ok(Vec::new());
    };
    let number = number.to_string();
    let other = |pane: &Pane| {
        let label = pane.label?;
        let task = rex::labelled_task(label)?;
        (task != number).then(|| label.to_string())
    };
    Ok(panes(&list)?.iter().filter_map(other).collect())
}

/// Close what is the task's in a workspace of its own that `neighbours` share now, and leave the
/// workspace: its named panes, and any other in its worktree but the one that tsk runs in.
pub(super) fn close_beside(
    program: &Path,
    here: &HerdrHere,
    workspace: &str,
    (number, worktree): (u64, &Path),
    neighbours: &[String],
) -> Result<WorkspaceClosed, String> {
    let mut done = WorkspaceClosed::default();
    let Some(list) = listed(program, workspace)? else {
        return Ok(done);
    };
    let digits = number.to_string();
    for pane in panes(&list)? {
        let ours = match pane.label.and_then(rex::labelled_task) {
            Some(task) => task == digits,
            None => pane.runs_in(worktree) && here.pane.as_deref() != Some(pane.id),
        };
        if ours {
            done.closed |= close_pane(program, workspace, pane.id)?;
        }
    }
    done.left = Some(format!(
        "herdr workspace {workspace} stays open: it holds {}",
        neighbours.join(", ")
    ));
    Ok(done)
}
