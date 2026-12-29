//! `tsk focus` goes to the pane of a task's agent and changes nothing.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use tsk_tui::domain::{AgentHost, Dispatch, DomainState, ProvenanceOrigin, TaskScope};
use tsk_tui::store::TaskStore;

static SEQ: AtomicU64 = AtomicU64::new(0);

struct World(PathBuf);

impl World {
    /// T1, whose agent runs in the stand-in Rex, T2 in Herdr, and T3, which never was dispatched.
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tsk-cli-focus-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let stub = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rex-stub.sh");
        std::os::unix::fs::symlink(stub, dir.join("rex")).expect("stub");
        for (file, content) in [
            (
                "blocks",
                r#"{"blocks":[{"block_id":"block:b","label":"t1-builder","window_id":"window:w"}]}"#,
            ),
            ("windows", r#"{"windows":[{"window_id":"window:w"}]}"#),
            ("status", r#"{"records":[]}"#),
            (
                "process",
                r#"{"last_exit":null,"foreground":{"pid":42,"name":"claude"}}"#,
            ),
        ] {
            fs::write(dir.join(format!("{file}.json")), content).expect("answer");
        }
        let mut state = DomainState::new();
        for host in [Some(AgentHost::Rex), Some(AgentHost::Herdr), None] {
            let id = state
                .create_assigned(
                    "Look at me",
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                    Some("builder".into()),
                )
                .expect("task");
            let Some(host) = host else { continue };
            let record = Dispatch {
                argv: vec!["claude".into()],
                worktree: "/w".into(),
                branch: "tsk/t1".into(),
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
            };
            state.record_dispatch(id, record).expect("record");
        }
        TaskStore::new(dir.join("state"))
            .reload_merge_save(&mut state)
            .expect("save");
        Self(dir)
    }

    /// Exit code, stdout and stderr of `tsk`, in the session `session` of Rex or in none.
    fn run(&self, args: &[&str], session: Option<&str>) -> (Option<i32>, String, String) {
        let path = std::env::var("PATH").unwrap_or_default();
        let output = Command::new(env!("CARGO_BIN_EXE_tsk"))
            .args(args)
            .arg("--state-dir")
            .arg(self.0.join("state"))
            .env("PATH", format!("{}:{path}", self.0.display()))
            .env("TSK_NO_UPDATE_CHECK", "1")
            .env_remove("HERDR_ENV")
            .env_remove("REX_BLOCK")
            .env_remove("REX_SESSION")
            .env_remove("TSK_AGENT")
            .envs(session.map(|session| ("REX_SESSION", session)))
            .output()
            .expect("run tsk");
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (
            output.status.code(),
            text(&output.stdout),
            text(&output.stderr),
        )
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn it_focuses_the_agents_block_and_changes_nothing() {
    let world = World::new();
    let store = || fs::read(world.0.join("state/tsk.json")).expect("store");
    let before = store();
    let (code, stdout, stderr) = world.run(&["focus", "T1"], Some("session:stub"));
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(stdout, "went to T1's agent\n");
    let calls = fs::read_to_string(world.0.join("rex.log")).expect("log");
    assert!(calls.contains("api call session.focus_block"), "{calls}");
    assert_eq!(store(), before);
}

#[test]
fn each_refusal_has_its_code() {
    let world = World::new();
    let refused = |args: &[&str], session: Option<&str>, exit: i32, start: &str| {
        let (code, _, stderr) = world.run(args, session);
        assert_eq!(code, Some(exit), "{stderr}");
        assert!(stderr.contains(&format!("tsk focus: {start}")), "{stderr}");
    };
    let rex = Some("session:stub");
    refused(&["focus"], rex, 2, "task number is required");
    refused(&["focus", "T1", "--json"], rex, 2, "unknown focus argument");
    refused(&["focus", "T9"], rex, 1, "unknown-task: T9");
    refused(&["focus", "T3"], rex, 1, "not-dispatched: T3");
    refused(&["focus", "T2"], rex, 1, "unsupported-host: T2");
    refused(&["focus", "T1"], None, 1, "no-host: T1");
    let exited = r#"{"last_exit":{"code":1},"child":null,"foreground":null}"#;
    fs::write(world.0.join("process.json"), exited).expect("process");
    refused(&["focus", "T1"], rex, 1, "agent-gone: T1");
}
