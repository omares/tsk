//! Merging a task's branch on this machine, against real repositories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use crate::agents::MergeMethod;
use crate::domain::{AgentHost, Dispatch};

use super::super::*;
use super::rex::rex_repo;

const BRANCH: &str = "tsk/t1-fix-login";

/// A repository on `main` with a task's branch in a worktree, or in the project's own folder.
struct Repo {
    root: PathBuf,
    project: PathBuf,
    record: Dispatch,
    host: SystemDispatchHost,
}

impl Repo {
    fn new(name: &str, in_place: bool) -> Self {
        let (root, project) = rex_repo(&format!("local-merge-{name}"));
        let root = root.canonicalize().expect("root");
        let project = root.join(project.file_name().expect("name"));
        let host = SystemDispatchHost::in_state_dir(root.join("state"));
        let worktree = match in_place {
            true => project.clone(),
            false => root.join("task"),
        };
        let repo = Self {
            record: Dispatch {
                argv: Vec::new(),
                worktree: worktree.to_string_lossy().into_owned(),
                branch: BRANCH.into(),
                base: Some("main".into()),
                base_ref: Some("refs/heads/main".into()),
                base_commit: None,
                base_remote: None,
                host: AgentHost::Rex,
                session: "session:s/window:w".into(),
                at: SystemTime::UNIX_EPOCH,
                cleaned: false,
                env: None,
                operation_id: None,
            },
            root,
            project,
            host,
        };
        for (key, value) in [("user.name", "t"), ("user.email", "t@example.com")] {
            repo.git(&["config", key, value]);
        }
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo.commit(&repo.project, "shared.txt", "one\n", "Shared");
        match in_place {
            true => repo.git(&["switch", "-q", "-c", BRANCH]),
            false => {
                let path = repo.record.worktree.clone();
                repo.git(&["worktree", "add", "-q", "-b", BRANCH, &path])
            }
        };
        repo
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.project, args)
    }

    fn task(&self) -> PathBuf {
        PathBuf::from(&self.record.worktree)
    }

    fn commit(&self, dir: &Path, file: &str, content: &str, message: &str) {
        fs::write(dir.join(file), content).expect("write");
        self.git_in(dir, &["add", "-f", file]);
        self.git_in(dir, &["commit", "-q", "-m", message]);
    }

    fn work(&self) {
        self.commit(&self.task(), "a.txt", "a\n", "Add a");
        self.commit(&self.task(), "b.txt", "b\n", "Add b");
    }

    fn pick(&self) -> LocalPick {
        LocalPick {
            tip: self.git(&["rev-parse", BRANCH]),
            title: "Fix login".into(),
        }
    }

    fn merge(&mut self, method: MergeMethod) -> Result<LocalMerge, String> {
        let (project, record, pick) = (self.project.clone(), self.record.clone(), self.pick());
        self.host.merge_locally(&project, &record, &pick, method)
    }

    fn clean(&mut self, merged_tip: Option<String>) -> Result<CleanupResult, CleanupError> {
        let plan = CleanupPlanRow {
            task_id: uuid::Uuid::from_u128(1),
            number: 1,
            title: "Fix login".into(),
            project: self.project.clone(),
            record: self.record.clone(),
            refs: CleanupRefs::Cached,
            merged_tip,
        };
        clean_planned_with_host(&plan, HostKind::Standalone, &mut self.host)
    }

    fn inspect(&mut self) -> CleanupInspection {
        let (project, record) = (self.project.clone(), self.record.clone());
        self.host
            .inspect_cleanup_cached(&project, &record, HostKind::Standalone)
            .expect("inspect")
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "--abbrev-ref", "HEAD"])
    }

    fn worktrees(&self) -> usize {
        self.git(&["worktree", "list"]).lines().count()
    }

    fn has_branch(&self) -> bool {
        !self.git(&["branch", "--list", BRANCH]).is_empty()
    }

    fn hook(&self, name: &str, script: &str) {
        let path = self.project.join(".git/hooks").join(name);
        fs::create_dir_all(path.parent().expect("hooks")).expect("hooks");
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("hook");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn each_method_merges_into_the_checked_out_base_and_cleanup_removes_everything() {
    for (method, commits, subject) in [
        (
            MergeMethod::Merge,
            3,
            "Merge branch 'tsk/t1-fix-login' into main",
        ),
        (MergeMethod::Squash, 1, "Fix login"),
        (MergeMethod::Rebase, 2, "Add b"),
    ] {
        for in_place in [false, true] {
            let case = format!("{method:?}, in place: {in_place}");
            let mut repo = Repo::new("methods", in_place);
            repo.work();
            if !in_place {
                repo.commit(&repo.project, "main.txt", "m\n", "On main");
            }
            let before = repo.git(&["rev-parse", "main"]);
            let merged = repo.merge(method).expect(&case);
            assert_eq!(
                (merged.base.as_str(), &merged.ahead),
                ("main", &None),
                "{case}"
            );
            assert_eq!(repo.head(), "main", "{case}");
            let count = repo.git(&["rev-list", "--count", &format!("{before}..main")]);
            assert_eq!(count, commits.to_string(), "{case}");
            assert_eq!(repo.git(&["log", "-1", "--format=%s"]), subject, "{case}");
            assert!(repo.project.join("a.txt").exists(), "{case}");
            assert_eq!(repo.git(&["status", "--porcelain"]), "", "{case}");
            assert!(repo.has_branch(), "{case}: the merge alone deletes nothing");

            let cleaned = repo.clean(Some(merged.tip)).expect(&case);
            assert_eq!(
                cleaned.branch,
                BranchCleanup::Removed,
                "{case}: {cleaned:?}"
            );
            assert!(!repo.has_branch(), "{case}");
            assert_eq!(repo.worktrees(), 1, "{case}");
        }
    }
}

#[test]
fn a_squash_of_one_commit_keeps_its_message() {
    let mut repo = Repo::new("one-commit", false);
    repo.commit(&repo.task(), "a.txt", "a\n", "fix: login\n\nBecause.");
    repo.merge(MergeMethod::Squash).expect("merge");
    let message = repo.git(&["log", "-1", "--format=%B"]);
    assert_eq!(message, "fix: login\n\nBecause.");
}

#[test]
fn merging_what_the_base_has_already_changes_nothing_and_succeeds() {
    for method in [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase] {
        let mut repo = Repo::new("again", false);
        repo.work();
        repo.merge(method).expect("first");
        let before = repo.git(&["rev-parse", "main"]);
        repo.merge(method).expect("second");
        assert_eq!(repo.git(&["rev-parse", "main"]), before, "{method:?}");
        let left = repo.project.join(".git/SQUASH_MSG").exists();
        assert!(!left, "{method:?}: no message for the next commit");
    }
}

#[test]
fn a_base_that_is_checked_out_nowhere_is_merged_in_a_worktree_that_goes_again() {
    let mut repo = Repo::new("nowhere", false);
    repo.work();
    repo.git(&["switch", "-q", "-c", "mine"]);
    fs::write(repo.project.join("unsaved.txt"), "mine").expect("write");
    // What a killed tsk left there does not stop the next one.
    let pick = repo.pick();
    repo.host.hold_repository(&repo.project).expect("lock");
    let lock = fs::read_dir(repo.root.join("state/merging")).expect("dir");
    let lock = lock.flatten().next().expect("lock").path();
    let left = lock.with_extension("");
    repo.git(&["worktree", "add", "-q", &left.to_string_lossy(), "main"]);

    repo.merge(MergeMethod::Merge).expect("merge");
    assert_eq!(repo.head(), "mine");
    assert!(repo.project.join("unsaved.txt").exists());
    assert!(!repo.project.join("a.txt").exists());
    repo.git(&["merge-base", "--is-ancestor", &pick.tip, "main"]);
    assert_eq!(repo.worktrees(), 2, "the folder and the task's");
    assert!(!left.exists());
}

/// Every reason to stop leaves the base, the folder and the task as they were.
#[test]
fn whatever_stops_a_merge_is_undone() {
    type Prepare = fn(&Repo);
    let conflict: Prepare = |repo| {
        repo.commit(&repo.task(), "shared.txt", "task\n", "Task");
        let other = repo.root.join("other");
        let path = other.to_string_lossy().into_owned();
        repo.git(&["worktree", "add", "-q", "--detach", &path, "main"]);
        repo.commit(&other, "shared.txt", "main\n", "Main");
        let commit = repo.git_in(&other, &["rev-parse", "HEAD"]);
        repo.git(&["worktree", "remove", &path]);
        match repo.head() == "main" {
            true => repo.git(&["reset", "-q", "--hard", &commit]),
            false => repo.git(&["branch", "-f", "main", &commit]),
        };
    };
    let hook: Prepare = |repo| {
        for name in ["pre-merge-commit", "pre-commit", "prepare-commit-msg"] {
            repo.hook(name, "echo 'tests failed' >&2; exit 1");
        }
    };
    let cases: [(&str, Prepare, &str); 2] = [
        ("conflict", conflict, "conflicts in shared.txt"),
        ("hook", hook, "tests failed"),
    ];
    for (name, prepare, reason) in cases {
        for method in [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase] {
            for place in ["checked out", "in place", "nowhere"] {
                let case = format!("{name}, {method:?}, {place}");
                let mut repo = Repo::new("stops", place == "in place");
                repo.work();
                prepare(&repo);
                if place == "nowhere" {
                    repo.git(&["switch", "-q", "-c", "mine"]);
                }
                let state = |repo: &Repo| {
                    let refs = repo.git(&["for-each-ref"]);
                    (
                        refs,
                        repo.head(),
                        repo.worktrees(),
                        repo.git(&["status", "--porcelain"]),
                    )
                };
                let before = state(&repo);
                let error = repo.merge(method).expect_err(&case);
                assert!(error.contains(reason), "{case}: {error}");
                assert!(!error.contains("undoing"), "{case}: {error}");
                assert_eq!(state(&repo), before, "{case}");
            }
        }
    }
}

#[test]
fn a_merge_refuses_before_it_starts() {
    let mut repo = Repo::new("refuses", false);
    repo.work();
    let before = repo.git(&["rev-parse", "main"]);
    let (project, record) = (repo.project.clone(), repo.record.clone());

    fs::write(project.join("mine.txt"), "mine").expect("write");
    let error = repo
        .merge(MergeMethod::Merge)
        .expect_err("the base's checkout");
    assert!(error.contains("uncommitted changes (mine.txt)"), "{error}");
    fs::remove_file(project.join("mine.txt")).expect("remove");

    fs::write(repo.task().join("more.txt"), "more").expect("write");
    let error = repo.merge(MergeMethod::Merge).expect_err("the task");
    assert_eq!(error, "the task has uncommitted changes");
    fs::remove_file(repo.task().join("more.txt")).expect("remove");

    // A file that Git ignores would be replaced without a word.
    fs::write(project.join(".git/info/exclude"), "a.txt\n").expect("exclude");
    fs::write(project.join("a.txt"), "secret").expect("write");
    let error = repo.merge(MergeMethod::Merge).expect_err("ignored");
    assert!(error.contains("replace ignored files"), "{error}");
    assert_eq!(fs::read_to_string(project.join("a.txt")).unwrap(), "secret");
    fs::remove_file(project.join("a.txt")).expect("remove");

    let old = repo.pick();
    repo.commit(&repo.task(), "c.txt", "c\n", "Add c");
    let method = MergeMethod::Merge;
    let error = repo.host.merge_locally(&project, &record, &old, method);
    assert!(error.expect_err("moved").contains("changed meanwhile"));

    let no_base = Dispatch {
        base_ref: Some("refs/remotes/origin/gone".into()),
        base_remote: Some("origin".into()),
        ..record
    };
    let error = repo
        .host
        .merge_locally(&project, &no_base, &repo.pick(), method);
    assert_eq!(error.expect_err("no base"), "there is no local branch gone");
    assert_eq!(repo.git(&["rev-parse", "main"]), before);
}

#[test]
fn a_local_merge_is_enough_when_the_recorded_base_is_a_remotes() {
    let mut repo = Repo::new("remote-base", false);
    let origin = repo.root.join("origin.git").to_string_lossy().into_owned();
    repo.git(&["init", "-q", "--bare", &origin]);
    repo.git(&["remote", "add", "origin", &origin]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    repo.record.base = Some("origin/main".into());
    repo.record.base_ref = Some("refs/remotes/origin/main".into());
    repo.record.base_remote = Some("origin".into());
    repo.work();

    let here = repo.inspect().here;
    assert!(!here.merged() && !here.gone);
    let ahead = here.base.and_then(|base| base.ahead).expect("a remote");
    assert_eq!(ahead.line("main"), "main is not ahead of origin/main");

    let merged = repo.merge(MergeMethod::Merge).expect("merge");
    let line = merged.ahead.expect("a remote").line("main");
    assert_eq!(line, "main is 3 commits ahead of origin/main");
    assert!(repo.inspect().here.merged());
    // The base here has it, whether or not this tsk made the merge.
    let cleaned = repo.clean(None).expect("clean");
    assert_eq!(cleaned.branch, BranchCleanup::Removed);
    let pushed = repo.git(&["ls-remote", "origin"]);
    assert!(!pushed.contains(BRANCH), "{pushed}");
    let behind = repo.git(&["rev-list", "--count", "origin/main..main"]);
    assert_eq!(behind, "3", "nothing was pushed");
}

#[test]
fn a_merged_branch_in_the_project_folder_goes_and_the_folder_is_back_on_the_base() {
    let mut repo = Repo::new("folder", true);
    repo.work();
    let kept = repo.clean(None).expect("clean");
    assert_eq!(kept.branch_reason, Some(BranchRetentionReason::NotMerged));
    assert_eq!(repo.head(), BRANCH, "not merged: the folder stays");

    repo.git(&["branch", "-f", "main", BRANCH]);
    assert!(repo.inspect().here.checked_out);
    fs::write(repo.project.join("unsaved.txt"), "mine").expect("write");
    let kept = repo.clean(None).expect("clean");
    assert_eq!(kept.branch_reason, Some(BranchRetentionReason::InPlace));
    assert_eq!(repo.head(), BRANCH, "uncommitted: the folder stays");
    fs::remove_file(repo.project.join("unsaved.txt")).expect("remove");

    // Git checks a branch out in one place only, so the folder cannot go there.
    let other = repo.root.join("other").to_string_lossy().into_owned();
    repo.git(&["worktree", "add", "-q", &other, "main"]);
    let kept = repo.clean(None).expect("clean");
    assert_eq!(kept.branch_reason, Some(BranchRetentionReason::InPlace));
    assert!(kept.warning.expect("why").contains("main"));
    repo.git(&["worktree", "remove", &other]);

    let cleaned = repo.clean(None).expect("clean");
    assert_eq!(cleaned.branch, BranchCleanup::Removed);
    assert_eq!(cleaned.worktree, WorktreeCleanup::InPlace);
    assert_eq!((repo.head().as_str(), repo.has_branch()), ("main", false));
}

#[test]
fn a_branch_that_is_deleted_already_leaves_nothing_to_keep() {
    let mut repo = Repo::new("gone", true);
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["branch", "-q", "-D", BRANCH]);
    assert!(repo.inspect().here.gone);
    let cleaned = repo.clean(None).expect("clean");
    assert_eq!(
        (cleaned.branch, cleaned.branch_reason),
        (BranchCleanup::Gone, None)
    );

    let mut repo = Repo::new("gone-worktree", false);
    let task = repo.task();
    repo.git_in(&task, &["switch", "-q", "--detach"]);
    repo.git(&["branch", "-q", "-D", BRANCH]);
    repo.commit(&task, "a.txt", "a\n", "On no branch");
    let refused = repo.clean(None).expect_err("commits that nothing else has");
    assert!(refused.to_string().contains("on no branch"), "{refused}");
    repo.git_in(&task, &["reset", "-q", "--hard", "main"]);
    let cleaned = repo.clean(None).expect("clean");
    assert_eq!(cleaned.branch, BranchCleanup::Gone);
    assert!(!task.exists());
}

#[test]
fn commits_made_after_the_merge_keep_the_branch() {
    let mut repo = Repo::new("late", false);
    repo.work();
    let merged = repo.merge(MergeMethod::Squash).expect("merge");
    repo.commit(&repo.task(), "late.txt", "late\n", "Late");
    let cleaned = repo.clean(Some(merged.tip)).expect("clean");
    assert_eq!(cleaned.branch_reason, Some(BranchRetentionReason::Advanced));
    assert!(repo.has_branch());
}
