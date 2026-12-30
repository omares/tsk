//! Bring the pane of a dispatched task's running agent to the front. Nothing on the task changes.

use crate::domain::{AgentHost, Dispatch, Task};

use super::{
    job::Job,
    naming::agent_name,
    route::{other_host, owned_elsewhere},
    DispatchHost, HostKind, PaneAgent, RootPaneError,
};

/// Why a joined device's board goes to no agent.
pub const FOCUS_ELSEWHERE: &str = "go to an agent only on the board's own machine";

/// Why no agent came to the front. Nothing changed on the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusError {
    UnknownTask,
    SoftDeleted,
    NotDispatched,
    Cleaned,
    OtherMachine,
    /// tsk knows no Herdr call that focuses an agent's pane.
    HerdrDispatch,
    /// A Rex dispatch, asked for from another host.
    OtherHost,
    /// tsk runs in no host at all.
    NotInRex,
    AgentGone,
    /// No pane is labelled as the agent's, but its tab runs `process`, which may be the agent.
    Unlabelled {
        process: String,
    },
    Host(String),
    Store(String),
}

impl FocusError {
    /// The stable code `tsk focus` refuses with.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::SoftDeleted => "soft-deleted-task",
            Self::NotDispatched => "not-dispatched",
            Self::Cleaned => "already-cleaned",
            Self::OtherMachine => "other-machine",
            Self::HerdrDispatch => "unsupported-host",
            Self::OtherHost => "other-host",
            Self::NotInRex => "no-host",
            Self::AgentGone => "agent-gone",
            Self::Unlabelled { .. } | Self::Host(_) => "host-failed",
            Self::Store(_) => "store-error",
        }
    }

    /// The line for the task called `task`, such as `T12`.
    pub fn message(&self, task: &str) -> String {
        match self {
            Self::UnknownTask => format!("{task} is not on the board"),
            Self::SoftDeleted => format!("{task} is deleted"),
            Self::NotDispatched => format!("{task} has no dispatch, so no agent to go to"),
            Self::Cleaned => format!("{task}'s dispatch was cleaned up"),
            Self::OtherMachine => format!("{task}'s agent is on another machine"),
            Self::HerdrDispatch => {
                format!("{task}'s agent is in Herdr: tsk goes to agents in Rex only")
            }
            Self::OtherHost => other_host(AgentHost::Rex, "go to its agent"),
            Self::NotInRex => format!("{task}'s agent is in Rex: go to it from a Rex pane"),
            Self::AgentGone => format!("{task}'s agent is not running"),
            Self::Unlabelled { process } => {
                format!("no pane is labelled as {task}'s agent, but its tab runs {process}")
            }
            Self::Host(reason) | Self::Store(reason) => reason.clone(),
        }
    }
}

impl From<RootPaneError> for FocusError {
    fn from(error: RootPaneError) -> Self {
        match error {
            RootPaneError::WorkspaceGone(_) => Self::AgentGone,
            RootPaneError::Failed(reason) => Self::Host(reason),
        }
    }
}

/// Whose agent to go to, handed to [`DispatchHost::begin_focus`].
#[derive(Debug, Clone)]
pub struct FocusRequest {
    pub number: u64,
    /// The dispatch as recorded.
    record: Dispatch,
    /// The name the agent was launched under, when the task still tells.
    agent: Option<String>,
}

impl FocusRequest {
    /// Refuse what the task and the host kind alone rule out: the host is not asked.
    pub fn new(task: &Task, host_kind: HostKind) -> Result<Self, FocusError> {
        if task.soft_deleted {
            return Err(FocusError::SoftDeleted);
        }
        let record = task.dispatch.as_ref().ok_or(FocusError::NotDispatched)?;
        if record.cleaned {
            return Err(FocusError::Cleaned);
        }
        if record.env.is_some() {
            return Err(FocusError::OtherMachine);
        }
        if record.host == AgentHost::Herdr {
            return Err(FocusError::HerdrDispatch);
        }
        if owned_elsewhere(record, host_kind) {
            return Err(FocusError::OtherHost);
        }
        if !host_kind.is_hosted() {
            return Err(FocusError::NotInRex);
        }
        let number = task.number.ok_or(FocusError::NotDispatched)?;
        let assignee = task.dispatched_agent();
        Ok(Self {
            number,
            record: record.clone(),
            agent: (!assignee.is_empty()).then(|| agent_name(number, assignee)),
        })
    }
}

/// What the person sees once a pane has the focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneFocus {
    Shown,
    /// It has the focus in another session, which the host's app did not bring to the front.
    OtherSession,
    /// It has the focus, but the host did not say which session tsk is in.
    Unknown,
}

impl PaneFocus {
    pub fn message(self, number: u64) -> String {
        match self {
            Self::Shown => format!("went to T{number}'s agent"),
            // Short enough for a status row of 80 columns.
            Self::OtherSession => {
                format!("T{number}'s agent is in another Rex session: switch to that session")
            }
            Self::Unknown => {
                format!("T{number}'s agent has the focus, but its session may not be the one shown")
            }
        }
    }
}

/// Handle for a focus on its way off the board's event loop.
pub type FocusJob = Job<Result<PaneFocus, FocusError>>;

/// The pane the agent runs in now, wherever its tab was moved.
fn running_pane(
    request: &FocusRequest,
    host: &mut impl DispatchHost,
) -> Result<String, FocusError> {
    let found = host.agent_to_focus(&request.record, request.agent.as_deref())?;
    if found.agent == PaneAgent::Absent {
        return Err(FocusError::AgentGone);
    }
    Ok(found.pane)
}

/// Find the agent's pane and focus it.
pub fn focus_agent_with_host(
    request: &FocusRequest,
    host: &mut impl DispatchHost,
) -> Result<PaneFocus, FocusError> {
    let pane = running_pane(request, host)?;
    host.focus_pane(&pane).map_err(FocusError::Host)
}
