//! Bring the pane of a dispatched task's running agent to the front. Nothing on the task changes.

use crate::domain::{AgentHost, Task};

use super::{job::Job, naming::agent_name, DispatchHost, HostKind, PaneAgent, RootPaneError};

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
    /// tsk does not run in Rex.
    NotInRex,
    AgentGone,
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
            Self::NotInRex => "no-host",
            Self::AgentGone => "agent-gone",
            Self::Host(_) => "host-failed",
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
            Self::NotInRex => format!("{task}'s agent is in Rex: go to it from a Rex pane"),
            Self::AgentGone => format!("{task}'s agent is not running"),
            Self::Host(reason) | Self::Store(reason) => reason.clone(),
        }
    }
}

/// Whose agent to go to, handed to [`DispatchHost::begin_focus`].
#[derive(Debug, Clone)]
pub struct FocusRequest {
    pub number: u64,
    /// The recorded workspace.
    session: String,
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
        if host_kind != HostKind::Rex {
            return Err(FocusError::NotInRex);
        }
        let number = task.number.ok_or(FocusError::NotDispatched)?;
        let assignee = task.dispatched_agent();
        Ok(Self {
            number,
            session: record.session.clone(),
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
}

impl PaneFocus {
    pub fn message(self, number: u64) -> String {
        match self {
            Self::Shown => format!("went to T{number}'s agent"),
            // Short enough for a status row of 80 columns.
            Self::OtherSession => {
                format!("T{number}'s agent is in another Rex session: switch to that session")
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
    match host.find_agent(&request.session, request.agent.as_deref()) {
        Ok(found) if found.agent != PaneAgent::Absent => Ok(found.pane),
        Ok(_) | Err(RootPaneError::WorkspaceGone(_)) => Err(FocusError::AgentGone),
        Err(RootPaneError::Failed(reason)) => Err(FocusError::Host(reason)),
    }
}

/// Find the agent's pane and focus it.
pub fn focus_agent_with_host(
    request: &FocusRequest,
    host: &mut impl DispatchHost,
) -> Result<PaneFocus, FocusError> {
    let pane = running_pane(request, host)?;
    host.focus_pane(&pane).map_err(FocusError::Host)
}
