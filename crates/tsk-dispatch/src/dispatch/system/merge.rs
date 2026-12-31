//! Merging a task's branch into its base with Git alone. Nothing is pushed.
//!
//! The merge runs where the base is checked out, so Git's hooks and settings apply as in a merge
//! by hand. Whatever stops it is undone, which is safe because it starts only in a clean checkout.

use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use crate::agents::MergeMethod;
use crate::domain::Dispatch;
use crate::fsperm;
use crate::git_base::git_process_output_outliving_tsk;

use super::super::local_merge::{local_base, Ahead, BaseHere, BranchHere, LocalMerge, LocalPick};
use super::git::{
    cleanup_query, commit_of, git_worktree_entries, porcelain_paths, worktree_status,
};
use super::in_place::{self, checkout_root, head, is_project_folder, switch, Head};
use super::{herdr::command_failure, SystemDispatchHost, REMOVAL_TIMEOUT};

/// Longest one Git step of a merge may take: a hook, or a signature that a person confirms.
const MERGE_TIMEOUT: Duration = Duration::from_secs(120);

/// Holds the locks, and the worktree of a merge whose base is checked out nowhere.
const MERGING_DIR: &str = "merging";

/// `record`'s branch in `project`, and the local branch of its base.
pub(super) fn branch_here(project: &Path, record: &Dispatch) -> Result<BranchHere, String> {
    let branch = format!("refs/heads/{}", record.branch);
    let name = local_base(record);
    let base = name.as_ref().map(|name| format!("refs/heads/{name}"));
    let format = "--format=%(refname) %(objectname) %(upstream)";
    let mut args = vec!["for-each-ref", format, branch.as_str()];
    args.extend(base.as_deref());
    let refs = cleanup_query(project, &args)?;
    if !refs.status.success() {
        return Err(command_failure("git for-each-ref", &refs));
    }
    let refs = String::from_utf8_lossy(&refs.stdout).into_owned();
    let find = |reference: &str| {
        refs.lines().find_map(|line| {
            let mut fields = line.split(' ');
            (fields.next() == Some(reference))
                .then(|| (fields.next().unwrap_or(""), fields.next().unwrap_or("")))
        })
    };
    let tip = find(&branch).map(|(tip, _)| tip.to_string());
    let found = name.zip(base.as_deref().and_then(find));
    let base = match found {
        None => None,
        Some((name, (commit, upstream))) => Some(BaseHere {
            has_branch: match &tip {
                Some(tip) => tip == commit || is_ancestor(project, tip, commit)?,
                None => false,
            },
            ahead: ahead_of(project, record, commit, upstream),
            name,
        }),
    };
    Ok(BranchHere {
        gone: tip.is_none(),
        tip,
        checked_out: false,
        base,
    })
}

/// How far `commit`, the local base, is ahead of its remote: the branch it follows, else the
/// recorded base when that is a remote's.
fn ahead_of(project: &Path, record: &Dispatch, commit: &str, upstream: &str) -> Option<Ahead> {
    let recorded = record.base_ref.as_deref();
    let upstream = match upstream {
        "" => recorded.filter(|base| base.starts_with("refs/remotes/"))?,
        upstream => upstream,
    };
    let range = format!("{upstream}..{commit}");
    let count = cleanup_query(project, &["rev-list", "--count", &range]).ok()?;
    let commits = String::from_utf8_lossy(&count.stdout).trim().parse().ok()?;
    let short = upstream
        .strip_prefix("refs/remotes/")
        .or_else(|| upstream.strip_prefix("refs/heads/"))
        .unwrap_or(upstream);
    Some(Ahead {
        upstream: short.into(),
        commits,
    })
}

fn is_ancestor(project: &Path, commit: &str, of: &str) -> Result<bool, String> {
    let merged = cleanup_query(project, &["merge-base", "--is-ancestor", commit, of])?;
    match merged.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(command_failure("git merge-base", &merged)),
    }
}

/// What a lock file and a merge's worktree are called for the repository of `root`.
fn repository_key(root: &Path) -> Result<String, String> {
    let dir = cleanup_query(root, &["rev-parse", "--git-common-dir"])?;
    if !dir.status.success() {
        return Err(command_failure("git rev-parse", &dir));
    }
    let dir = root.join(String::from_utf8_lossy(&dir.stdout).trim());
    let mut hasher = DefaultHasher::new();
    dir.canonicalize().unwrap_or(dir).hash(&mut hasher);
    Ok(format!("{:016x}", hasher.finish()))
}

/// Where a merge happens, and what has to be put back after it.
enum Place {
    /// The base was checked out there already.
    CheckedOut(PathBuf),
    /// The project's folder, which had the task's branch checked out.
    Folder(PathBuf),
    /// A worktree for this merge alone.
    Temporary(PathBuf),
}

impl Place {
    fn dir(&self) -> &Path {
        match self {
            Self::CheckedOut(dir) | Self::Folder(dir) | Self::Temporary(dir) => dir,
        }
    }
}

impl SystemDispatchHost {
    /// Hold the repository of `root` against another tsk that merges or switches there.
    pub(in crate::dispatch) fn hold_repository(&self, root: &Path) -> Result<File, String> {
        let failed = |error: std::io::Error| format!("could not lock the repository: {error}");
        let directory = self.state_dir.join(MERGING_DIR);
        fsperm::ensure_private_dir(&directory).map_err(failed)?;
        let path = directory.join(format!("{}.lock", repository_key(root)?));
        let file = fsperm::open_lock_file(&path).map_err(failed)?;
        let asked = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::Error(error)) => return Err(failed(error)),
                Err(std::fs::TryLockError::WouldBlock) if asked.elapsed() >= MERGE_TIMEOUT => {
                    return Err("another merge in this repository is still under way".into())
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(100))
                }
            }
        }
    }

    /// Put the project's folder back on the local base when `record`'s branch is checked out.
    pub(super) fn leave_for_base_impl(
        &mut self,
        project: &Path,
        record: &Dispatch,
    ) -> Result<(), String> {
        let root = checkout_root(project).ok_or("git cannot name the project's checkout")?;
        let _held = self.hold_repository(&root)?;
        if head(&root)? != Head::Branch(record.branch.clone()) {
            return Ok(());
        }
        let base = existing_base(&root, record)?;
        in_place::leave_branch(&root, &record.branch, &base)
    }

    pub(super) fn merge_locally_impl(
        &mut self,
        project: &Path,
        record: &Dispatch,
        pick: &LocalPick,
        method: MergeMethod,
    ) -> Result<LocalMerge, String> {
        let root = checkout_root(project).ok_or("git cannot name the project's checkout")?;
        let _held = self.hold_repository(&root)?;
        let branch = record.branch.as_str();
        let tip = pick.tip.as_str();
        match commit_of(&root, &format!("refs/heads/{branch}"))? {
            Some(now) if now == tip => {}
            Some(_) => return Err(format!("{branch} has changed meanwhile; look at it again")),
            None => return Err("branch no longer available".into()),
        }
        let base = existing_base(&root, record)?;
        let in_folder = is_project_folder(project, Path::new(&record.worktree));
        let unsaved = match in_folder {
            true => in_place::uncommitted(project, branch).ok_or("git status failed")?,
            false => worktree_status(Path::new(&record.worktree))?,
        };
        if !unsaved.is_empty() {
            return Err("the task has uncommitted changes".into());
        }
        if !is_ancestor(&root, tip, &format!("refs/heads/{base}"))? {
            let temporary = self
                .state_dir
                .join(MERGING_DIR)
                .join(repository_key(&root)?);
            let on_branch = in_folder && head(&root)? == Head::Branch(branch.into());
            let place = find_place(&root, &base, on_branch, temporary)?;
            let merged = merge_in(place.dir(), &base, branch, pick, method);
            put_back(&root, &place, &base, branch, merged)?;
        }
        let ahead = branch_here(&root, record)
            .ok()
            .and_then(|here| here.base?.ahead);
        Ok(LocalMerge {
            base,
            method,
            tip: tip.into(),
            ahead,
        })
    }
}

/// The local branch of the recorded base, which has to exist.
fn existing_base(root: &Path, record: &Dispatch) -> Result<String, String> {
    let base = local_base(record).ok_or("no recorded base")?;
    match commit_of(root, &format!("refs/heads/{base}"))? {
        Some(_) => Ok(base),
        None => Err(format!("there is no local branch {base}")),
    }
}

/// Where `base` is checked out, or gets checked out for this merge.
fn find_place(
    root: &Path,
    base: &str,
    on_branch: bool,
    temporary: PathBuf,
) -> Result<Place, String> {
    // Left by a tsk that was killed: nobody else can be in it while the repository is held.
    if temporary.symlink_metadata().is_ok() {
        remove_temporary(root, &temporary);
    }
    if on_branch {
        switch(root, &[base], base)?;
        return Ok(Place::Folder(root.into()));
    }
    let reference = format!("refs/heads/{base}");
    let there = git_worktree_entries(root)?
        .into_iter()
        .find(|(_, branch)| branch.as_deref() == Some(reference.as_str()));
    if let Some((Some(path), _)) =
        there.filter(|(path, _)| path.as_ref().is_some_and(|it| it.is_dir()))
    {
        return Ok(Place::CheckedOut(path));
    }
    let path = temporary
        .to_str()
        .ok_or("the state directory is not UTF-8")?;
    let args = ["worktree", "add", "--quiet", path, base];
    let added = git_process_output_outliving_tsk(root, &args, REMOVAL_TIMEOUT, &mut |_| {});
    let failure = match added {
        Ok(output) if output.status.success() => return Ok(Place::Temporary(temporary)),
        Ok(output) => command_failure("git worktree add", &output),
        Err(error) => error,
    };
    remove_temporary(root, &temporary);
    Err(failure)
}

fn remove_temporary(root: &Path, temporary: &Path) {
    let path = temporary.to_string_lossy();
    let args = ["worktree", "remove", "--force", &path];
    let _ = git_process_output_outliving_tsk(root, &args, REMOVAL_TIMEOUT, &mut |_| {});
    if temporary.symlink_metadata().is_ok() {
        let _ = std::fs::remove_dir_all(temporary);
        let _ = cleanup_query(root, &["worktree", "prune"]);
    }
}

/// Leave `place` as it was found, but a folder stays on the base once `merged` is a success.
fn put_back(
    root: &Path,
    place: &Place,
    base: &str,
    branch: &str,
    merged: Result<(), String>,
) -> Result<(), String> {
    match (place, merged) {
        (Place::Temporary(path), merged) => {
            remove_temporary(root, path);
            merged
        }
        (Place::Folder(_), Err(reason)) => match in_place::leave_branch(root, base, branch) {
            Ok(()) => Err(reason),
            Err(left) => Err(format!("{reason}; {base} is still checked out: {left}")),
        },
        (_, merged) => merged,
    }
}

/// Merge into `base`, checked out in `dir`, or leave `dir` as it was.
fn merge_in(
    dir: &Path,
    base: &str,
    branch: &str,
    pick: &LocalPick,
    method: MergeMethod,
) -> Result<(), String> {
    refuse_unready(dir, base, &pick.tip)?;
    let before = commit_of(dir, "HEAD")?.ok_or("the base has no commit")?;
    let made = match method {
        MergeMethod::Merge => merge_commit(dir, base, branch, pick),
        MergeMethod::Squash => squash(dir, &before, pick),
        MergeMethod::Rebase => replay(dir, &pick.tip),
    };
    made.map_err(|reason| match undo(dir, &before) {
        Ok(()) => reason,
        Err(left) => format!("{reason}; undoing it in {} failed: {left}", dir.display()),
    })
}

/// Refuse what an undo could not bring back.
fn refuse_unready(dir: &Path, base: &str, tip: &str) -> Result<(), String> {
    let files = porcelain_paths(&worktree_status(dir)?);
    if !files.is_empty() {
        return Err(format!(
            "{}, where {base} is checked out, has uncommitted changes ({})",
            dir.display(),
            some_of(&files)
        ));
    }
    for unfinished in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
        if commit_of(dir, unfinished)?.is_some() {
            return Err(format!("{} is in the middle of a merge", dir.display()));
        }
    }
    // Git replaces an ignored file, such as a local `.env`, without a word.
    let added = [
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
        "--diff-filter=A",
        "HEAD",
        tip,
    ];
    let added = succeeded("git diff", cleanup_query(dir, &added)?)?;
    let there = added
        .split('\0')
        .filter(|path| !path.is_empty() && dir.join(path).symlink_metadata().is_ok())
        .collect::<Vec<_>>();
    if there.is_empty() {
        return Ok(());
    }
    let ignored = [
        "--literal-pathspecs",
        "ls-files",
        "-z",
        "--others",
        "--ignored",
    ];
    let args = [&ignored[..], &["--exclude-standard", "--"], &there].concat();
    let ignored = succeeded("git ls-files", cleanup_query(dir, &args)?)?;
    let ignored = ignored
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    match ignored.is_empty() {
        true => Ok(()),
        false => Err(format!(
            "the merge would replace ignored files in {} ({})",
            dir.display(),
            some_of(&ignored)
        )),
    }
}

fn some_of(files: &[String]) -> String {
    let named = files.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    match files.len() {
        0..=3 => named,
        count => format!("{named} and {} more", count - 3),
    }
}

fn succeeded(name: &str, output: Output) -> Result<String, String> {
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(command_failure(name, &output)),
    }
}

/// One step of the merge. It finishes even when tsk exits meanwhile.
fn step(dir: &Path, args: &[&str]) -> Result<(), String> {
    let output = git_process_output_outliving_tsk(dir, args, MERGE_TIMEOUT, &mut |_| {})?;
    if output.status.success() {
        return Ok(());
    }
    let unmerged = cleanup_query(dir, &["diff", "--name-only", "-z", "--diff-filter=U"])?;
    let files = String::from_utf8_lossy(&unmerged.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    if !files.is_empty() {
        return Err(format!("conflicts in {}", some_of(&files)));
    }
    // The end of it says what failed: a hook may have run a whole test suite before.
    let said = [output.stdout.as_slice(), output.stderr.as_slice()].concat();
    let said = String::from_utf8_lossy(&said);
    let lines = said
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    match lines.is_empty() {
        true => Err(format!("git {} failed ({})", args[0], output.status)),
        false => Err(lines[lines.len().saturating_sub(5)..].join(" ")),
    }
}

fn merge_commit(dir: &Path, base: &str, branch: &str, pick: &LocalPick) -> Result<(), String> {
    let message = format!("Merge branch '{branch}' into {base}\n\n{}", pick.title);
    let args = ["merge", "--no-ff", "--commit", "--no-squash", "--no-edit"];
    step(dir, &[&args[..], &["-m", &message, &pick.tip]].concat())?;
    match is_ancestor(dir, &pick.tip, "HEAD")? {
        true => Ok(()),
        false => Err("git merged something else".into()),
    }
}

fn squash(dir: &Path, before: &str, pick: &LocalPick) -> Result<(), String> {
    let range = format!("{before}..{}", pick.tip);
    let log = |format: &str| {
        let args = ["log", "--reverse", "--no-merges", format, &range];
        succeeded("git log", cleanup_query(dir, &args)?)
    };
    let subjects = log("--format=* %s")?;
    let message = match subjects.lines().count() {
        1 => log("--format=%B")?,
        _ => format!("{}\n\n{subjects}", pick.title),
    };
    step(dir, &["merge", "--squash", "--ff", &pick.tip])?;
    let staged = cleanup_query(dir, &["diff", "--cached", "--quiet"])?;
    if staged.status.success() {
        // The base has these changes already. Git still left a message for the next commit.
        return undo(dir, before);
    }
    step(dir, &["commit", "--quiet", "-m", message.trim()])
}

/// The commits of `tip` on top of the base, without those it has already and without merges, as a
/// rebase does.
fn replay(dir: &Path, tip: &str) -> Result<(), String> {
    let range = format!("HEAD...{tip}");
    let missing = [
        "rev-list",
        "--reverse",
        "--no-merges",
        "--right-only",
        "--cherry-pick",
        &range,
    ];
    let missing = succeeded("git rev-list", cleanup_query(dir, &missing)?)?;
    let commits = missing.lines().collect::<Vec<_>>();
    if commits.is_empty() {
        return Ok(());
    }
    step(
        dir,
        &[&["cherry-pick", "--allow-empty"][..], &commits].concat(),
    )
}

/// Bring `dir`, which was clean at `before`, back there. Files that Git did not write stay.
fn undo(dir: &Path, before: &str) -> Result<(), String> {
    let _ = cleanup_query(dir, &["cherry-pick", "--quit"]);
    let reset = git_process_output_outliving_tsk(
        dir,
        &["reset", "--quiet", "--merge", before],
        MERGE_TIMEOUT,
        &mut |_| {},
    )?;
    succeeded("git reset", reset).map(|_| ())
}
