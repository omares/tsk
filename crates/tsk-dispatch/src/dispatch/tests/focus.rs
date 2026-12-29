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
            r#"{{"results":[{{"query":"block:b","status":"resolved","target":{{"kind":"block","block_id":"block:b","session_id":"{session}","window_id":"window:w"}}}}]}}"#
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

    fn clients(&self, clients: &[&str]) {
        let listed = format!(r#"{{"clients":[{}]}}"#, clients.join(","));
        fs::write(self.0.join("clients.json"), listed).expect("clients");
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
    let refused = refuse(&task(rex()), HostKind::Standalone);
    assert_eq!(refused, FocusError::NotInRex);
    let refused = refuse(&task(rex()), HostKind::Herdr);
    assert_eq!(refused, FocusError::OtherHost);
    assert_eq!(
        refused.message("T1"),
        "dispatched in Rex; go to its agent from Rex"
    );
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
fn a_minimized_agent_comes_back_before_it_gets_the_focus() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:stub");
    let layers = |state: &str| {
        let view = format!(
            r#"{{"windows":[{{"layers":[
                {{"layer_id":"layer:t","blocks":[{{"block_id":"block:x"}}]}},
                {{"layer_id":"layer:o","state":"minimized","blocks":[{{"block_id":"block:o"}}]}},
                {{"layer_id":"layer:f"{state},"blocks":[{{"block_id":"block:b"}}]}}]}}]}}"#
        );
        fs::write(temp.0.join("view.json"), view).expect("view");
    };
    let blocks = |layer: &str| {
        let block = |id: &str, label: &str, layer: &str| {
            format!(
                r#"{{"block_id":"{id}","label":"{label}","window_id":"window:w","layer_id":"{layer}"}}"#
            )
        };
        let (board, agent) = (
            block("block:x", "tsk", "layer:t"),
            block("block:b", "t1-builder", layer),
        );
        let listed = format!(r#"{{"blocks":[{board},{agent}]}}"#);
        fs::write(temp.0.join("blocks.json"), listed).expect("blocks");
    };
    blocks("layer:t");
    focus_agent_with_host(&request(), &mut host).expect("focused");
    assert!(temp.calls("session.view").is_empty(), "nothing floats");
    blocks("layer:f");
    layers("");
    focus_agent_with_host(&request(), &mut host).expect("focused");
    assert!(temp.calls("set_layer_state").is_empty(), "it is in sight");

    layers(r#","state":"minimized""#);
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Shown);
    let calls = temp.calls("api call session.");
    let [.., restored, focused] = calls.as_slice() else {
        panic!("{calls:?}");
    };
    assert_eq!(
        restored,
        r#"api call session.set_layer_state {"focus":true,"layer_id":"layer:f","session_id":"session:stub","state":"normal"}"#
    );
    assert!(focused.contains("session.focus_block"), "{focused}");

    // Rex says whether the pane was reached: a layer that stays as it was does not.
    fs::write(temp.0.join("layer-stays"), "").expect("flag");
    let calls = || {
        let calls = temp.calls("api call session.");
        [calls.len(), temp.calls("set_layer_state").len()]
    };
    let before = calls();
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Shown);
    let asked = temp.calls("api call session.");
    assert!(asked.last().expect("asked").contains("focus_block"));
    // The view, the layer, and the focus.
    assert_eq!(calls(), [before[0] + 3, before[1] + 1], "{asked:?}");
}

#[test]
fn a_minimized_agent_is_brought_back_in_the_session_its_tab_moved_to() {
    let temp = TempDir::new();
    let stub = rex_stub(&temp.0, "t1-builder");
    temp.host("session:there");
    fs::write(temp.0.join("away"), "session:stub").expect("away");
    let blocks = r#"{"blocks":[
        {"block_id":"block:x","label":"tsk","window_id":"window:w","layer_id":"layer:t"},
        {"block_id":"block:b","label":"t1-builder","window_id":"window:w","layer_id":"layer:f"}]}"#;
    fs::write(temp.0.join("blocks.json"), blocks).expect("blocks");
    let view = r#"{"windows":[{"layers":[
        {"layer_id":"layer:f","state":"minimized","blocks":[{"block_id":"block:b"}]}]}]}"#;
    fs::write(temp.0.join("view.json"), view).expect("view");
    let here = rex::RexHere {
        block: Some("block:b".into()),
        session: None,
    };
    let focus = rex::focus_block(&stub, &here, "session:stub/block:b");
    assert_eq!(focus, Ok(PaneFocus::Shown));
    for method in ["set_layer_state", "focus_block"] {
        let calls = temp.calls(method);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].contains("session:there"), "{calls:?}");
    }
}

#[test]
fn an_agent_in_another_session_is_shown_by_the_app_or_said_to_be_there() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:board");
    let mut go = || focus_agent_with_host(&request(), &mut host).expect("focused");
    let other = r#"{"client_id":"client:other","info":{"kind":"app"},"connection_state":"connected","session_ids":["session:x"]}"#;
    let stale = r#"{"client_id":"client:stale","info":{"kind":"app"},"connection_state":"lost","session_ids":["session:board"]}"#;
    let cli = r#"{"client_id":"client:cli","info":{"kind":"cli"},"connection_state":"connected","session_ids":["session:board"]}"#;
    let app = r#"{"client_id":"client:app","info":{"kind":"app"},"connection_state":"connected","session_ids":["session:board"]}"#;
    temp.clients(&[other, stale, cli, app]);
    assert_eq!(go(), PaneFocus::Shown);
    let asked = "do session.select session_id=session:stub window_id=window:w -C client:app";
    assert_eq!(temp.calls("session.select"), [asked]);
    // Rex may leave the state out, or name one that tsk does not know.
    for state in ["", r#""connection_state":"reconnecting","#] {
        let unsure = app.replace(r#""connection_state":"connected","#, state);
        temp.clients(&[stale, &unsure]);
        assert_eq!(go(), PaneFocus::Shown);
    }
    assert_eq!(temp.calls("session.select"), [asked; 3]);

    // No app that shows tsk, or two of them: none is asked.
    for clients in [&[other, stale, cli][..], &[app, app]] {
        temp.clients(clients);
        assert_eq!(go(), PaneFocus::OtherSession);
    }
    assert_eq!(temp.calls("session.select").len(), 3);

    temp.clients(&[app]);
    fs::write(temp.0.join("select-fails"), "").expect("flag");
    assert_eq!(go(), PaneFocus::OtherSession);
}

#[test]
fn a_session_rex_cannot_name_is_not_taken_for_another_one() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:stub");
    fs::write(temp.0.join("resolve.json"), "{}").expect("resolve");
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Unknown);
    assert_eq!(temp.calls("session.focus_block").len(), 1);
    assert!(temp.calls("session.select").is_empty());
}

#[test]
fn what_is_said_fits_one_row() {
    for focus in [
        PaneFocus::Shown,
        PaneFocus::OtherSession,
        PaneFocus::Unknown,
    ] {
        assert!(focus.message(1234).chars().count() < 80, "{focus:?}");
    }
}

#[test]
fn a_tab_that_runs_something_under_another_label_says_so_and_not_how_to_relaunch() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "mine");
    rex_reports(&temp.0, &[], "claude", None);
    let mut host = temp.host("session:stub");
    let refused = focus_agent_with_host(&request(), &mut host).expect_err("refused");
    assert_eq!(refused.code(), "host-failed");
    assert_eq!(
        refused.message("T1"),
        "no pane is labelled as T1's agent, but its tab runs claude"
    );
    assert!(temp.calls("session.focus_block").is_empty());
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
