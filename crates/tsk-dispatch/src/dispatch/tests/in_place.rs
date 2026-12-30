//! Dispatches that work on a branch in the project's own folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use uuid::Uuid;

use crate::agents::AgentProfiles;
use crate::domain::{AgentHost, Dispatch, DomainState, HumanStatus, ProvenanceOrigin, TaskScope};
use crate::store::TaskStore;

use super::super::*;
use super::kit::*;
use super::rex::{rex_block_runs, rex_layout, rex_log, rex_repo, rex_stub};

struct Folder {
    root: PathBuf,
    project: PathBuf,
    profiles: AgentProfiles,
    state: DomainState,
    host: SystemDispatchHost,
}

impl Folder {
    fn new(name: &str) -> Self {
        let (root, project) = rex_repo(name);
        fs::create_dir_all(root.join("state")).expect("state dir");
        fs::write(
            root.join("state/config.toml"),
            "[dispatch]\ncheckout = \"branch\"\n",
        )
        .expect("config");
        let stub = rex_stub(&root, "t1-implementer");
        let host = SystemDispatchHost::in_state_dir(root.join("state"))
            .on(HostKind::Rex)
            .with_rex(&stub)
            .in_rex_session(Some("session:stub".into()));
        Self {
            root,
            project,
            profiles: profiles().1,
            state: DomainState::new(),
            host,
        }
    }

    fn task(&mut self, title: &str, notes: Option<&str>) -> Uuid {
        let scope = TaskScope::Project {
            path: self.project.to_string_lossy().into_owned(),
        };
        let assignee = Some("implementer".into());
        let origin = ProvenanceOrigin::Manual;
        let id = self
            .state
            .create_assigned(title, notes.map(Into::into), scope, origin, None, assignee)
            .expect("task");
        self.state.assign_numbers_for_persistence();
        self.save();
        id
    }

    /// Set `checkout` of the agent's profile to `own`, and of its project and `[dispatch]` to
    /// `others`, `None` for not set.
    fn checkouts(&mut self, others: Option<&str>, own: &str) {
        let others = others.map_or(String::new(), |others| {
            let project = self.project.display();
            format!(
                "[dispatch]\ncheckout = \"{others}\"\n[project.'{project}']\n\
                 checkout = \"{others}\"\n"
            )
        });
        let config =
            format!("{others}[agent.implementer]\ncommand = [\"runner\"]\ncheckout = \"{own}\"\n");
        fs::write(self.root.join("state/config.toml"), config).expect("config");
        self.profiles = AgentProfiles::load(self.root.join("state")).expect("profiles");
    }

    fn clean(&mut self, id: Uuid) {
        clean_with_host(&mut self.state, id, HostKind::Rex, &mut self.host).expect("clean");
        self.save();
        self.close_tab();
    }

    fn previews_in_place(&mut self, id: Uuid) -> bool {
        let base = Some("main");
        preview_prompt(&self.state, id, &self.profiles, base, &mut self.host)
            .expect("preview")
            .in_place
    }

    /// `record` works in the project folder, or in the one worktree beside it.
    fn assert_place(&self, record: &Dispatch, in_place: bool, case: &str) {
        let worktree = Path::new(&record.worktree);
        assert_eq!(worktree == self.project, in_place, "{case}");
        assert_eq!(self.worktrees(), if in_place { 1 } else { 2 }, "{case}");
    }

    fn save(&mut self) {
        let store = TaskStore::new(self.root.join("state"));
        store.save(&self.state).expect("save");
    }

    fn dispatch(&mut self, id: Uuid, again: bool) -> Result<DispatchResult, String> {
        let launched = run_with_host_base(
            &mut self.state,
            id,
            &self.profiles,
            again,
            HostKind::Rex,
            Some("main"),
            &mut self.host,
        );
        self.save();
        launched.map_err(|error| error.to_string())
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.project)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// The stub's tab is gone, and its agent with it.
    fn close_tab(&self) {
        let closed = r#"{"session_id":"session:stub","windows":[]}"#;
        fs::write(self.root.join("windows.json"), closed).expect("windows");
        fs::write(self.root.join("blocks.json"), r#"{"blocks":[]}"#).expect("blocks");
    }

    /// Another process launches `task` right now, or stopped at `stage`.
    fn launching(&self, task: Uuid, stage: LaunchStage, branch: &str) -> LaunchClaim {
        let (claim, _) = LaunchClaim::take(&self.root.join("state"), task).expect("claim");
        let note = LaunchNote {
            stage,
            project: self.project.clone(),
            replaces: None,
            record: Dispatch {
                argv: Vec::new(),
                worktree: self.project.to_string_lossy().into_owned(),
                branch: branch.into(),
                base: None,
                base_ref: None,
                base_commit: None,
                base_remote: None,
                host: AgentHost::Rex,
                session: String::new(),
                at: SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
            agent: "t1-implementer".into(),
            launcher: String::new(),
            naming: None,
            tabs_before: None,
            shares_tab: false,
            undo: None,
        };
        claim.note(&note).expect("note");
        claim
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "--abbrev-ref", "HEAD"])
    }

    fn worktrees(&self) -> usize {
        self.git(&["worktree", "list"]).lines().count()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_dispatch_works_on_a_branch_in_the_project_folder_and_cleanup_keeps_uncommitted_work() {
    let mut folder = Folder::new("in-place");
    let id = folder.task("Fix login", None);
    let preview = preview_prompt(
        &folder.state,
        id,
        &folder.profiles,
        Some("main"),
        &mut folder.host,
    )
    .expect("preview");
    assert!(preview.in_place);

    let result = folder.dispatch(id, false).expect("dispatch");
    assert_eq!(Path::new(&result.record.worktree), folder.project);
    assert_eq!(preview.worktree.as_ref(), Some(&result.record.worktree));
    assert_eq!(folder.head(), "tsk/t1-fix-login");
    assert_eq!(folder.worktrees(), 1, "no worktree");
    let cwd = format!("\"cwd\":\"{}\"", folder.project.display());
    assert!(rex_log(&folder.root).contains(&cwd));

    fs::write(folder.project.join("unsaved.txt"), "work").expect("write");
    let cleaned = clean_with_host(&mut folder.state, id, HostKind::Rex, &mut folder.host)
        .expect("uncommitted work is no reason to refuse: nothing is removed");
    assert_eq!(cleaned.worktree, WorktreeCleanup::InPlace);
    assert_eq!(cleaned.workspace, WorkspaceCleanup::Removed);
    assert_eq!(cleaned.outcome(), None);
    assert_eq!(folder.head(), "tsk/t1-fix-login");
    assert!(folder.project.join("unsaved.txt").exists());
}

#[test]
fn the_notes_decide_over_the_setting_both_ways() {
    let mut folder = Folder::new("asks-branch");
    fs::remove_file(folder.root.join("state/config.toml")).expect("worktree is the default");
    let id = folder.task("Fix login", Some("!worktree\n\n !Branch "));
    folder.dispatch(id, false).expect("dispatch");
    assert_eq!(
        (folder.head().as_str(), folder.worktrees()),
        ("tsk/t1-fix-login", 1)
    );

    let mut folder = Folder::new("asks-worktree");
    let id = folder.task("Fix login", Some("Details.\n\n!worktree"));
    let result = folder.dispatch(id, false).expect("dispatch");
    assert_ne!(Path::new(&result.record.worktree), folder.project);
    assert_eq!((folder.head().as_str(), folder.worktrees()), ("main", 2));
}

#[test]
fn the_profile_decides_over_project_and_dispatch_and_the_notes_over_the_profile() {
    for (others, own, notes, in_place) in [
        ("worktree", "branch", None, true),
        ("branch", "worktree", None, false),
        ("branch", "branch", Some("!worktree"), false),
        ("worktree", "worktree", Some("!branch"), true),
    ] {
        let case = format!("{others}, {own}, {notes:?}");
        let mut folder = Folder::new("profile-checkout");
        folder.checkouts(Some(others), own);
        let id = folder.task("Fix login", notes);
        assert_eq!(folder.previews_in_place(id), in_place, "{case}");
        let result = folder.dispatch(id, false).expect("dispatch");
        folder.assert_place(&result.record, in_place, &case);
    }
}

#[test]
fn a_relaunch_keeps_the_place_of_the_dispatch_whatever_the_profile_says_by_then() {
    for (first, then) in [("branch", "worktree"), ("worktree", "branch")] {
        let mut folder = Folder::new("profile-relaunch");
        folder.checkouts(None, first);
        let id = folder.task("Fix login", None);
        let before = folder.dispatch(id, false).expect("dispatch").record;
        folder.close_tab();
        folder.checkouts(None, then);
        let in_place = first == "branch";
        assert_eq!(folder.previews_in_place(id), in_place, "{first}");
        let after = folder.dispatch(id, true).expect("again").record;
        assert_eq!(after.worktree, before.worktree, "{first}");
        folder.assert_place(&after, in_place, first);
    }
}

#[test]
fn a_relaunch_after_a_cleanup_follows_the_profile_as_it_is_by_then() {
    for (first, then) in [("branch", "worktree"), ("worktree", "branch")] {
        let mut folder = Folder::new("profile-cleaned");
        folder.checkouts(None, first);
        let id = folder.task("Fix login", None);
        folder.dispatch(id, false).expect("dispatch");
        folder.clean(id);
        // The task's branch stays checked out here, and git takes it in one place only.
        folder.git(&["switch", "-q", "main"]);
        folder.checkouts(None, then);
        let in_place = then == "branch";
        assert_eq!(folder.previews_in_place(id), in_place, "{then}");
        let record = folder.dispatch(id, true).expect("again").record;
        folder.assert_place(&record, in_place, then);
    }
}

#[test]
fn uncommitted_changes_refuse_a_launch_and_stay() {
    let mut folder = Folder::new("in-place-dirty");
    let id = folder.task("Fix login", None);
    fs::write(folder.project.join("mine.txt"), "mine").expect("write");
    let refused = folder.dispatch(id, false).expect_err("dirty");
    assert!(refused.contains("uncommitted changes"), "{refused}");
    assert!(refused.contains("!worktree"), "{refused}");
    assert_eq!(folder.head(), "main");
    assert_eq!(folder.git(&["branch", "--list", "tsk/*"]), "");
    assert!(folder.project.join("mine.txt").exists());
}

#[test]
fn one_task_works_in_the_folder_until_it_is_done() {
    let mut folder = Folder::new("in-place-one");
    let first = folder.task("First", None);
    let second = folder.task("Second", None);
    folder.dispatch(first, false).expect("first");
    let refused = folder.dispatch(second, false).expect_err("held");
    assert!(refused.contains("T1 works in"), "{refused}");
    // Its agent or a person switched away: the task still works there.
    folder.git(&["switch", "-q", "main"]);
    let refused = folder.dispatch(second, false).expect_err("held");
    assert!(refused.contains("T1 works in"), "{refused}");
    assert_eq!(folder.head(), "main");

    let done = HumanStatus::Done;
    folder.state.set_status(first, done).expect("done");
    folder.save();
    let refused = folder.dispatch(second, false).expect_err("agent runs");
    assert!(refused.contains("the agent of T1 still runs"), "{refused}");
    folder.close_tab();
    folder.dispatch(second, false).expect("free");
    assert_eq!(folder.head(), "tsk/t2-second");
}

/// Its pane shares a tab: the task's own agent holds the folder there, and a neighbour does not.
#[test]
fn a_done_task_in_a_shared_tab_holds_the_folder_only_with_its_own_agent() {
    let mut folder = Folder::new("in-place-shared");
    let first = folder.task("First", None);
    let second = folder.task("Second", None);
    folder.dispatch(first, false).expect("first");
    let record = folder.state.get(first).unwrap().dispatch.clone().unwrap();
    let record = Dispatch {
        session: "session:stub/block:b".into(),
        ..record
    };
    folder.state.record_dispatch(first, record).expect("record");
    let done = HumanStatus::Done;
    folder.state.set_status(first, done).expect("done");
    folder.save();
    folder.git(&["switch", "-q", "main"]);

    let neighbour = ("block:other", "t9-implementer", "window:w");
    rex_block_runs(&folder.root, "block:b", "");
    let exited = ("block:b", "exited agent", "window:w");
    let agent = ("block:c", "t1-implementer", "window:w");
    let process = serde_json::json!({"foreground": {"name": "claude", "cwd": folder.project}});
    fs::write(
        folder.root.join("process-block:c.json"),
        process.to_string(),
    )
    .expect("process");
    rex_layout(&folder.root, &["window:w"], &[neighbour, exited, agent]);
    let refused = folder.dispatch(second, false).expect_err("agent runs");
    assert!(refused.contains("the agent of T1 still runs"), "{refused}");

    rex_layout(&folder.root, &["window:w"], &[neighbour, exited]);
    folder.dispatch(second, false).expect("free");
}

#[test]
fn cleaning_a_relaunched_pane_in_the_folder_leaves_no_launcher() {
    let mut folder = Folder::new("in-place-pane-launcher");
    let first = folder.task("First", None);
    folder.dispatch(first, false).expect("first");
    let record = folder.state.get(first).unwrap().dispatch.clone().unwrap();
    let record = Dispatch {
        session: "session:stub/block:b".into(),
        ..record
    };
    folder.state.record_dispatch(first, record).expect("record");
    folder.save();
    fs::write(
        folder.root.join("sessions.json"),
        r#"{"sessions":[{"session_id":"session:stub"}]}"#,
    )
    .expect("sessions");
    rex_block_runs(&folder.root, "block:b", "");
    let launchers = |folder: &Folder| {
        let files = fs::read_dir(folder.root.join("state/launchers")).expect("launchers");
        files
            .filter(|file| {
                let name = file.as_ref().expect("file").file_name();
                name.to_string_lossy().contains("rex-pane")
            })
            .count()
    };
    folder.dispatch(first, true).expect("relaunch");
    assert_eq!(launchers(&folder), 1);
    let host = &mut folder.host;
    clean_with_host(&mut folder.state, first, HostKind::Rex, host).expect("clean");
    assert_eq!(launchers(&folder), 0);
}

/// Two launches at once, or one whose record is not saved yet: each has its note before it
/// switches anything.
#[test]
fn a_launch_under_way_holds_the_folder_and_a_dead_one_only_with_an_agent_or_its_branch() {
    let mut folder = Folder::new("in-place-launching");
    let first = folder.task("First", None);
    let second = folder.task("Second", None);
    let held = |folder: &mut Folder| {
        let refused = folder.dispatch(second, false).expect_err("held");
        assert!(refused.contains("a launch of T1 is under way"), "{refused}");
        assert_eq!(folder.git(&["branch", "--list", "tsk/t2*"]), "");
    };
    let running = folder.launching(first, LaunchStage::Creating, "tsk/t1-first");
    held(&mut folder);
    drop(running);
    folder.git(&["switch", "-q", "-c", "tsk/t1-first"]);
    held(&mut folder);
    folder.git(&["switch", "-q", "main"]);
    drop(folder.launching(first, LaunchStage::Launching, "tsk/t1-first"));
    held(&mut folder);
    drop(folder.launching(first, LaunchStage::Created, "tsk/t1-first"));
    folder
        .dispatch(second, false)
        .expect("nothing of it is there");
}

#[test]
fn a_task_on_its_own_branch_still_refuses_beside_another() {
    let mut folder = Folder::new("in-place-beside");
    let first = folder.task("First", None);
    let second = folder.task("Second", None);
    folder.dispatch(first, false).expect("first");
    // Unmerged work, so its branch stays.
    folder.git(&["commit", "-q", "--allow-empty", "-m", "work"]);
    folder.clean(first);
    folder.dispatch(second, false).expect("second");
    folder.git(&["switch", "-q", "tsk/t1-first"]);
    let refused = folder.dispatch(first, true).expect_err("T2 is there");
    assert!(refused.contains("T2 works in"), "{refused}");
}

/// A switch changes the whole checkout, whichever folder of it a project is.
#[test]
fn two_projects_in_one_repository_share_its_checkout() {
    let mut folder = Folder::new("in-place-nested");
    let root = folder.project.clone();
    fs::create_dir_all(root.join("api")).expect("api");
    fs::write(root.join("api/a.txt"), "a").expect("file");
    folder.git(&["add", "-A"]);
    folder.git(&["commit", "-q", "-m", "api"]);
    let first = folder.task("First", None);
    folder.project = root.join("api");
    let second = folder.task("Second", None);
    folder.dispatch(first, false).expect("first");
    let refused = folder.dispatch(second, false).expect_err("one checkout");
    assert!(refused.contains("T1 works in"), "{refused}");
    // An interrupted launch below the root is found again.
    let branch = folder.head();
    let api = root.join("api");
    let find = |host: &mut SystemDispatchHost, name: &str| {
        let by = WorktreeBy {
            path: &api,
            branch: Some(name),
        };
        let found = host.find_worktree(&api, by).expect("git");
        found.map(|found| found.path)
    };
    assert_eq!(find(&mut folder.host, &branch), Some(api.clone()));
    assert_eq!(find(&mut folder.host, "main"), None);
}

#[test]
fn a_switch_never_costs_work_that_git_does_not_mention() {
    // An ignored file that the base has.
    let mut folder = Folder::new("in-place-ignored");
    let id = folder.task("Fix login", None);
    fs::write(folder.project.join(".env"), "theirs").expect("env");
    folder.git(&["add", "-f", ".env"]);
    folder.git(&["commit", "-q", "-m", "env"]);
    folder.git(&["switch", "-q", "-c", "mine", "HEAD~1"]);
    fs::write(folder.project.join(".git/info/exclude"), ".env\n").expect("ignore");
    fs::write(folder.project.join(".env"), "secret").expect("env");
    folder.dispatch(id, false).expect_err("would replace it");
    let env = fs::read_to_string(folder.project.join(".env")).expect("env");
    assert_eq!((env.as_str(), folder.head().as_str()), ("secret", "mine"));

    // Commits that are on no branch.
    let mut folder = Folder::new("in-place-detached");
    let id = folder.task("Fix login", None);
    folder.git(&["switch", "-q", "--detach"]);
    folder.git(&["commit", "-q", "--allow-empty", "-m", "loose"]);
    let refused = folder.dispatch(id, false).expect_err("loose commit");
    assert!(refused.contains("on no branch"), "{refused}");
}

/// Git gives the status of the hook, though it has switched.
#[test]
fn a_failing_checkout_hook_does_not_hide_the_switch() {
    let mut folder = Folder::new("in-place-hook");
    let id = folder.task("Fix login", None);
    let hook = folder.project.join(".git/hooks/post-checkout");
    fs::create_dir_all(hook.parent().expect("hooks")).expect("hooks");
    crate::test_stub::write_stub(&hook, "#!/bin/sh\nexit 1\n", 0o755);
    folder.dispatch(id, false).expect("it has switched");
    assert_eq!(folder.head(), "tsk/t1-fix-login");
}

#[test]
fn a_tag_named_like_the_branch_does_not_detach_the_folder() {
    let mut folder = Folder::new("in-place-tag");
    let id = folder.task("Fix login", None);
    folder.git(&["tag", "main"]);
    let result = folder.dispatch(id, false).expect("dispatch");
    let error = DispatchError::Store("disk full".into());
    unrecorded(&mut folder.host, result.number, &launch_of(&result), error);
    assert_eq!(folder.git(&["symbolic-ref", "HEAD"]), "refs/heads/main");
}

#[test]
fn uncommitted_work_stops_a_merge_and_another_branch_stops_a_diff() {
    let mut folder = Folder::new("in-place-look");
    let id = folder.task("Fix login", None);
    let record = folder.dispatch(id, false).expect("dispatch").record;
    fs::write(folder.project.join("more.txt"), "more").expect("write");
    let look = |folder: &mut Folder| {
        let project = folder.project.clone();
        folder
            .host
            .inspect_cleanup_cached(&project, &record, HostKind::Rex)
            .expect("inspect")
    };
    let inspection = look(&mut folder);
    assert!(inspection.dirty && inspection.in_place);
    assert_eq!(inspection.dirty_files, ["more.txt"]);
    assert_eq!(folder.host.confirm_branch(&record), Ok(()));

    folder.git(&["switch", "-q", "main"]);
    assert!(!look(&mut folder).dirty, "not this task's any more");
    let refused = folder.host.confirm_branch(&record).expect_err("main");
    assert!(refused.contains("another branch"), "{refused}");
}

#[test]
fn a_launch_that_was_not_recorded_goes_back_to_the_branch_before() {
    let mut folder = Folder::new("in-place-undo");
    let id = folder.task("Fix login", None);
    let result = folder.dispatch(id, false).expect("dispatch");
    let failed = || DispatchError::Store("disk full".into());
    fs::write(folder.project.join("work.txt"), "work").expect("write");
    let kept = unrecorded(
        &mut folder.host,
        result.number,
        &launch_of(&result),
        failed(),
    )
    .to_string();
    assert!(
        kept.contains("left behind: tsk/t1-fix-login checked out"),
        "{kept}"
    );
    assert!(folder.project.join("work.txt").exists());

    fs::remove_file(folder.project.join("work.txt")).expect("remove");
    let undone = unrecorded(
        &mut folder.host,
        result.number,
        &launch_of(&result),
        failed(),
    )
    .to_string();
    assert!(undone.contains("launch undone"), "{undone}");
    assert_eq!(folder.head(), "main");
    assert_eq!(folder.git(&["branch", "--list", "tsk/*"]), "");
    assert_eq!(folder.worktrees(), 1);
}

#[test]
fn a_relaunch_goes_back_to_the_tasks_branch() {
    let mut folder = Folder::new("in-place-again");
    let id = folder.task("Fix login", None);
    folder.dispatch(id, false).expect("dispatch");
    folder.git(&["commit", "-q", "--allow-empty", "-m", "work"]);
    let tip = folder.git(&["rev-parse", "HEAD"]);
    clean_with_host(&mut folder.state, id, HostKind::Rex, &mut folder.host).expect("clean");
    folder.save();
    folder.git(&["switch", "-q", "main"]);
    // The stub goes on listing the tab: a launch that fails goes back to where it was.
    let refused = folder.dispatch(id, true).expect_err("still open");
    assert!(refused.contains("still open"), "{refused}");
    assert_eq!(folder.head(), "main");
    assert_eq!(folder.git(&["rev-parse", "tsk/t1-fix-login"]), tip);

    folder.close_tab();
    folder.dispatch(id, true).expect("again");
    assert_eq!(folder.head(), "tsk/t1-fix-login");
    assert_eq!(folder.git(&["rev-parse", "HEAD"]), tip);
}
