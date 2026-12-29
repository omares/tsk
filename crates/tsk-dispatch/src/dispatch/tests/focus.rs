//! Going to the pane of a task's agent in Rex.
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use super::super::{
    focus_agent_with_host, rex, FocusError, FocusRequest, HostKind, PaneFocus, SystemDispatchHost,
};
use super::{rex_reports, rex_stub};
use crate::domain::{
    AgentHost, Assignee, Dispatch, DomainState, ProvenanceOrigin, Task, TaskScope,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tsk-focus-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        Self(dir)
    }

    /// tsk in the Rex block `block:b`, which `session` holds.
    fn host(&self, session: &str) -> SystemDispatchHost {
        let found = format!(
            r#"{{"results":[{{"query":"block:b","status":"resolved","target":{{"kind":"block","block_id":"block:b","session_id":"{session}"}}}}]}}"#
        );
        fs::write(self.0.join("resolve.json"), found).expect("resolve");
        SystemDispatchHost::in_state_dir(self.0.join("state"))
            .on(HostKind::Rex)
            .with_rex(self.0.join("rex"))
            .in_rex(rex::RexHere {
                block: Some("block:b".into()),
                session: None,
            })
    }

    fn calls(&self, containing: &str) -> Vec<String> {
        let log = fs::read_to_string(self.0.join("rex.log")).unwrap_or_default();
        let calls = log.lines().filter(|line| line.contains(containing));
        calls.map(str::to_string).collect()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn record(host: AgentHost) -> Dispatch {
    Dispatch {
        argv: vec!["claude".into()],
        worktree: "/w".into(),
        branch: "tsk/t1-fix".into(),
        base: None,
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host,
        session: "session:stub/window:w".into(),
        at: SystemTime::UNIX_EPOCH,
        cleaned: false,
        env: None,
        operation_id: None,
    }
}

/// T1, dispatched to `builder` and given to `other` since.
fn task(record: Dispatch) -> Task {
    let mut state = DomainState::new();
    let id = state
        .create_assigned(
            "Fix it",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
            Some("builder".into()),
        )
        .expect("task");
    state.assign_numbers_for_persistence();
    state.record_dispatch(id, record.clone()).expect("record");
    state
        .assign(id, Some(Assignee::agent("other")))
        .expect("assign");
    // As given: recording a dispatch makes it a live one.
    Task {
        dispatch: Some(record),
        ..state.get(id).expect("task").clone()
    }
}

fn request() -> FocusRequest {
    FocusRequest::new(&task(record(AgentHost::Rex)), HostKind::Rex).expect("request")
}

#[test]
fn what_the_task_alone_rules_out_asks_no_host() {
    let refuse = |task: &Task, kind| FocusRequest::new(task, kind).expect_err("refused");
    let rex = || record(AgentHost::Rex);
    let never = Task {
        dispatch: None,
        ..task(rex())
    };
    assert_eq!(refuse(&never, HostKind::Rex), FocusError::NotDispatched);
    let deleted = Task {
        soft_deleted: true,
        ..task(rex())
    };
    assert_eq!(refuse(&deleted, HostKind::Rex), FocusError::SoftDeleted);
    let cleaned = task(Dispatch {
        cleaned: true,
        ..rex()
    });
    assert_eq!(refuse(&cleaned, HostKind::Rex), FocusError::Cleaned);
    let away = task(Dispatch {
        env: Some(crate::domain::EnvId::of_device(uuid::Uuid::nil())),
        ..rex()
    });
    assert_eq!(refuse(&away, HostKind::Rex), FocusError::OtherMachine);
    let herdr = task(record(AgentHost::Herdr));
    for kind in [HostKind::Herdr, HostKind::Rex, HostKind::Standalone] {
        assert_eq!(refuse(&herdr, kind), FocusError::HerdrDispatch);
    }
    for kind in [HostKind::Herdr, HostKind::Standalone] {
        assert_eq!(refuse(&task(rex()), kind), FocusError::NotInRex);
    }
}

#[test]
fn the_agents_own_block_gets_the_focus_and_the_app_stays_on_its_session() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:stub");
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Shown);
    let calls = temp.calls("session.focus_block");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].contains(r#""block_id":"block:b""#), "{calls:?}");
    assert!(calls[0].contains(r#""session_id":"session:stub""#));
    assert!(temp.calls("session.select").is_empty());
}

#[test]
fn an_agent_in_another_session_is_shown_by_the_app_or_said_to_be_there() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:board");
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Shown);
    let selected = temp.calls("session.select");
    assert_eq!(selected, ["do session.select session_id=session:stub"]);

    fs::write(temp.0.join("select-fails"), "").expect("flag");
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::OtherSession);
    assert!(focus.message(1).chars().count() < 78);
}

#[test]
fn a_gone_agent_or_a_silent_rex_focuses_nothing() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:stub");
    // The agent ended and left its shell.
    rex_reports(&temp.0, &[], "zsh", None);
    let refused = focus_agent_with_host(&request(), &mut host);
    assert_eq!(refused, Err(FocusError::AgentGone));
    // Only another task's block is in the tab, with its program ended.
    rex_reports(&temp.0, &[], "", None);
    let blocks =
        r#"{"blocks":[{"block_id":"block:b","label":"t2-builder","window_id":"window:w"}]}"#;
    fs::write(temp.0.join("blocks.json"), blocks).expect("blocks");
    let refused = focus_agent_with_host(&request(), &mut host);
    assert_eq!(refused, Err(FocusError::AgentGone));
    fs::write(temp.0.join("blocks.json"), "{}").expect("blocks");
    let refused = focus_agent_with_host(&request(), &mut host);
    assert!(matches!(refused, Err(FocusError::Host(_))), "{refused:?}");
    assert!(temp.calls("session.focus_block").is_empty());
}
