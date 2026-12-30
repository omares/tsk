//! `tsk focus`: bring the pane of a dispatched task's running agent to the front.

use std::path::PathBuf;

use crate::cli::common;
use crate::cli::context::InvocationContext;
use crate::cli::parser::TaskAddress;
use crate::dispatch::{focus_agent_with_host, FocusError, FocusRequest};
use crate::store::TaskStore;

/// The line that says what the person sees now.
pub fn run(
    target: TaskAddress,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<String, FocusError> {
    let state_dir = context.state_dir(state_dir);
    let (state_dir, mut host) = crate::cli::dispatch::system_host(Some(state_dir), context);
    let state = TaskStore::new(&state_dir)
        .load()
        .map_err(|error| FocusError::Store(error.to_string()))?;
    let task = common::find_task_id(&state, target)
        .and_then(|id| state.get(id))
        .ok_or(FocusError::UnknownTask)?;
    let request = FocusRequest::new(task, context.host_kind())?;
    // Finding the pane takes seconds when Rex is slow. It needs none of the board.
    drop(state);
    let focus = focus_agent_with_host(&request, &mut host)?;
    Ok(focus.message(request.number))
}
