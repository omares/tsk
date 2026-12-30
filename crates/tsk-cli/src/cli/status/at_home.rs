//! `tsk status` on a machine that works on the board of its Home. No agent is reached from here:
//! every change is a plain one, and what a completion moves on is Home's to say.

use super::{
    change_all, common, find_all, reply_and_start, run, BlockFlags, DomainState, HumanStatus,
    InvocationContext, ManyStatus, StartFlags, StartOutcome, StartReply, StatusError, StatusResult,
    Task, TaskAddress,
};
use crate::cli::home::HomeSession;
use crate::cli::serve::rpc::view::ANOTHER_MACHINE;
use crate::dispatch::{Released, ReleasedStart, LAUNCHES_ELSEWHERE, NO_LAUNCH_UNASSIGNED};
use crate::domain::OWNER;

fn load(context: &InvocationContext) -> Result<DomainState, StatusError> {
    context
        .load(&context.store(None))
        .map_err(StatusError::Store)
}

/// What Home started of the tasks that waited.
fn released(home: &HomeSession) -> Vec<Released> {
    let released = home.take_released().into_iter().map(|released| Released {
        number: released.number,
        after: released.after,
        start: match (released.started, released.needs_approval) {
            (true, _) => ReleasedStart::Started,
            (false, true) => ReleasedStart::NeedsApproval(ANOTHER_MACHINE.into()),
            (false, false) => ReleasedStart::Waits(LAUNCHES_ELSEWHERE),
        },
    });
    released.collect()
}

/// Why a start of `task` from here launches nothing: nobody is assigned, or its agent is one that
/// only Home launches.
fn no_launch(task: &Task, actor: &str) -> Option<&'static str> {
    if task.status == HumanStatus::Started || task.archived {
        return None;
    }
    if actor == OWNER && task.status != HumanStatus::Done && task.is_unattended() {
        return Some(NO_LAUNCH_UNASSIGNED);
    }
    let agent = task.agent_assignee().filter(|agent| *agent != actor);
    (agent.is_some() && task.dispatch.is_none()).then_some(LAUNCHES_ELSEWHERE)
}

fn waits(state: &DomainState, task: &Task, flags: StartFlags) -> Result<(), StatusError> {
    let asked = !flags.force && task.status != HumanStatus::Started;
    match state.waiting_text(task).filter(|_| asked) {
        Some(waiting) => Err(StatusError::AfterNotDone(waiting)),
        None => Ok(()),
    }
}

pub(super) fn done(
    target: TaskAddress,
    context: &InvocationContext,
    home: &HomeSession,
) -> Result<(StatusResult, Vec<Released>), StatusError> {
    let nothing = BlockFlags::default();
    let result = run(target, HumanStatus::Done, nothing, None, context)?;
    Ok((result, released(home)))
}

pub(super) fn started(
    target: TaskAddress,
    flags: StartFlags,
    context: &InvocationContext,
) -> Result<StartOutcome, StatusError> {
    let state = load(context)?;
    let task = common::find_task(&state, target).filter(|task| !task.soft_deleted);
    if let Some(task) = task {
        waits(&state, task, flags)?;
    }
    let reason = task
        .filter(|_| !flags.no_dispatch)
        .and_then(|task| no_launch(task, &context.actor));
    let nothing = BlockFlags::default();
    let result = run(target, HumanStatus::Started, nothing, None, context)?;
    Ok(match reason {
        Some(reason) => StartOutcome::NoLaunch(result, reason),
        None => StartOutcome::Status(result),
    })
}

pub(super) fn many(
    targets: &[TaskAddress],
    status: HumanStatus,
    flags: StartFlags,
    context: &InvocationContext,
    home: &HomeSession,
) -> Result<ManyStatus, (StatusError, TaskAddress)> {
    let first = targets[0];
    let state = load(context).map_err(|error| (error, first))?;
    let mut not_launched = Vec::new();
    if status == HumanStatus::Started {
        for (task, target) in find_all(&state, targets)? {
            waits(&state, &task, flags).map_err(|error| (error, target))?;
            let reason = no_launch(&task, &context.actor).filter(|_| !flags.no_dispatch);
            if let Some(reason) = reason {
                not_launched.push((task.name().expect("found tasks have a name"), reason));
            }
        }
    }
    let store = context.store(None);
    let results = context
        .transition(&store, |state| {
            Ok(match change_all(state, targets, status) {
                Ok(all) => (Ok(all.results), all.changed),
                Err(refused) => (Err(refused), false),
            })
        })
        .map_err(|error| (StatusError::Store(error), first))??;
    Ok(ManyStatus {
        results,
        released: released(home),
        delivered: Vec::new(),
        no_launch: not_launched,
    })
}

pub(super) fn started_reply(
    target: TaskAddress,
    flags: StartFlags,
    text: &str,
    context: &InvocationContext,
) -> Result<(StatusResult, StartReply), StatusError> {
    let state = load(context)?;
    if let Some(task) = common::find_task(&state, target) {
        waits(&state, task, flags)?;
    }
    let store = context.store(None);
    let changed = context.transition(&store, |state| {
        Ok(reply_and_start(state, target, text, &context.actor))
    });
    let (result, review, task) = changed.map_err(StatusError::Store)??;
    let reason = match task.agent_assignee() {
        Some(_) => task.dispatch.is_none().then_some(LAUNCHES_ELSEWHERE),
        None if context.actor == OWNER && task.is_unattended() => Some(NO_LAUNCH_UNASSIGNED),
        None => None,
    };
    Ok((
        result,
        StartReply {
            by: context.actor.clone(),
            review,
            delivered: None,
            no_launch: reason.filter(|_| !flags.no_dispatch),
            send: None,
        },
    ))
}
