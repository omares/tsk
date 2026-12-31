//! The cleanup card's words: each row's verdict and each option's sentence, built from what
//! the card inspected. The painter, the keys and the mouse all read the same option list, so
//! a line on the card is exactly what its key does.

use super::model::{agents_noun, CleanupPrompt, CleanupRow};
use super::selector::{CardChoice, CardOption, OptionCard, OptionSelector};
use crate::agents::MergeMethod;
use crate::dispatch::pr::{self, MergeRefusal, PrLookupError, PrState};

/// Past this many tasks an option line counts them instead of naming each one.
const NAMED_TASKS: usize = 6;

/// One of the card's choices, by its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupChoice {
    /// `m`: merge first, the open pull request or the branch on this machine.
    Merge,
    /// `y`: mark done and tidy up.
    Clean,
    /// `n`: mark done, keep everything.
    Keep,
}

impl CardChoice for CleanupChoice {
    fn key(self) -> &'static str {
        match self {
            Self::Merge => "m",
            Self::Clean => "y",
            Self::Keep => "n",
        }
    }

    fn intent(self) -> crate::ui::input::BoardIntent {
        use crate::ui::input::BoardIntent;
        match self {
            Self::Merge => BoardIntent::MergeCleanup,
            Self::Clean => BoardIntent::ConfirmCleanup,
            Self::Keep => BoardIntent::KeepCleanup,
        }
    }
}

/// One option line: its key, what it does to the PR or branch and then locally, and whether
/// it is the card's likely choice (bold).
pub type CleanupOption = CardOption<CleanupChoice>;

/// Where one card row stands, which decides its verdict and which options touch it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowVerdict {
    /// Uncommitted work: nothing but `n` touches it.
    Uncommitted,
    /// The branch is deleted already.
    Gone,
    /// The pull-request lookup is still running.
    CheckingPr,
    /// Merged and confirmed: `y` deletes the branch. The PR number when GitHub said so.
    Merged { pr: Option<u64> },
    /// An open pull request into the recorded base: `m` merges it.
    OpenPr { pr: u64 },
    /// The background merged check is still running.
    CheckingMerge,
    /// GitHub merged the PR, but the branch stays: the whole sentence why.
    MergedKept(String),
    /// Nothing confirms the merge either way: why.
    Unconfirmed(String),
    /// Not merged, with what is known about its pull request.
    NotMerged(Option<String>),
}

impl CleanupRow {
    /// The recorded base as GitHub names it (`main`), or the recorded name.
    pub fn base_name(&self) -> String {
        self.inspected
            .as_ref()
            .and_then(pr::record_base_branch)
            .unwrap_or_else(|| self.base.clone())
    }

    fn landed_pr(&self) -> Option<&pr::PullRequest> {
        match self.pr.landed.as_ref().map(|landed| &landed.lookup) {
            Some(Ok(Some(pr))) => Some(pr),
            _ => None,
        }
    }

    /// The number of the PR the lookup found, in any state.
    pub fn pr_number(&self) -> Option<u64> {
        self.landed_pr().map(|pr| pr.number)
    }

    /// An open PR into the recorded base, whatever the worktree holds.
    fn open_pr(&self) -> Option<u64> {
        let (landed, record) = (self.pr.landed.as_ref()?, self.inspected.as_ref()?);
        pr::mergeable(&landed.lookup, record)
            .ok()
            .map(|pr| pr.number)
    }

    pub fn verdict(&self) -> RowVerdict {
        if self.dirty {
            return RowVerdict::Uncommitted;
        }
        if self.here.gone {
            return RowVerdict::Gone;
        }
        if self.pr.probe.is_some() {
            return RowVerdict::CheckingPr;
        }
        // Cleanup never deletes a branch another worktree has checked out, merged or not.
        if self.checked_out_elsewhere {
            return RowVerdict::Unconfirmed("branch checked out in another worktree".into());
        }
        if self.branch_deletable() {
            let pr = self
                .landed_pr()
                .filter(|pr| pr.state == PrState::Merged)
                .map(|pr| pr.number);
            return RowVerdict::Merged { pr };
        }
        if let Some(pr) = self.open_pr() {
            return RowVerdict::OpenPr { pr };
        }
        if self.checking() {
            return RowVerdict::CheckingMerge;
        }
        let base = self.base_name();
        if let Some(pr) = self.landed_pr().filter(|pr| pr.state == PrState::Merged) {
            if pr.base != base {
                return RowVerdict::MergedKept(format!(
                    "PR #{} merged into {}, not {base}: the branch is kept",
                    pr.number, pr.base
                ));
            }
            let tip = self
                .pr
                .landed
                .as_ref()
                .and_then(|landed| landed.tip.as_ref());
            if tip.is_some_and(|tip| *tip != pr.head_oid) {
                return RowVerdict::MergedKept(format!(
                    "PR #{} merged, but the branch has newer commits: the branch is kept",
                    pr.number
                ));
            }
        }
        if let Some(reason) = self.unconfirmed_reason() {
            return RowVerdict::Unconfirmed(reason);
        }
        RowVerdict::NotMerged(self.not_merged_cause())
    }

    fn unconfirmed_reason(&self) -> Option<String> {
        if self.no_recorded_base() {
            Some("no recorded base".into())
        } else if self.check_failed {
            Some(
                if self
                    .warning
                    .as_deref()
                    .is_some_and(|warning| warning.contains("timed out"))
                {
                    "the check timed out".into()
                } else {
                    "the check failed".into()
                },
            )
        } else if self.unreachable_remote.is_some() {
            Some("offline (base fetch failed)".into())
        } else if !self.base_available {
            Some("base no longer available".into())
        } else {
            None
        }
    }

    /// What the pull-request lookup says about an unmerged branch. Without `gh`, the only
    /// hint left is that a squash merge reads as unmerged.
    fn not_merged_cause(&self) -> Option<String> {
        let (landed, record) = (self.pr.landed.as_ref()?, self.inspected.as_ref()?);
        let number = self.landed_pr().map_or(0, |pr| pr.number);
        match pr::mergeable(&landed.lookup, record) {
            Ok(_) => None,
            Err(MergeRefusal::GhUnavailable(PrLookupError::Missing)) => {
                Some("squash-merged? delete it by hand".into())
            }
            Err(MergeRefusal::GhUnavailable(PrLookupError::NotLoggedIn)) => {
                Some("gh is not logged in (gh auth login)".into())
            }
            Err(MergeRefusal::GhUnavailable(PrLookupError::NoGithubRemote)) => {
                Some("no GitHub remote".into())
            }
            Err(MergeRefusal::GhUnavailable(error)) => Some(error.message()),
            Err(MergeRefusal::NoPr) => Some("no pull request".into()),
            Err(MergeRefusal::NotOpen(state)) => Some(format!("PR #{number} {}", state.name())),
            Err(MergeRefusal::BaseMismatch { pr_base, base }) => {
                Some(format!("PR #{number} targets {pr_base}, not {base}"))
            }
        }
    }

    /// `3 uncommitted files`, and the first two names.
    fn uncommitted(&self) -> (String, Option<String>) {
        let count = self.dirty_files.len();
        if count == 0 {
            return ("uncommitted changes".into(), None);
        }
        let noun = if count == 1 { "file" } else { "files" };
        let mut names = self
            .dirty_files
            .iter()
            .take(2)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        if count > 2 {
            names.push_str(", …");
        }
        (format!("{count} uncommitted {noun}"), Some(names))
    }

    /// The single card's verdict line.
    pub fn verdict_line(&self) -> String {
        let base = self.base_name();
        match self.verdict() {
            RowVerdict::Uncommitted => {
                let open = self
                    .open_pr()
                    .map(|pr| format!("PR #{pr} is still open · "))
                    .unwrap_or_default();
                let it = if self.dirty_files.len() == 1 {
                    "it"
                } else {
                    "them"
                };
                let (count, names) = self.uncommitted();
                let names = names.map(|names| format!(" ({names})")).unwrap_or_default();
                if self.in_place {
                    return format!("{open}{count} in the project folder{names}: left as they are");
                }
                format!(
                    "{open}{count} in the worktree{names}: commit or discard {it} to merge or tidy up"
                )
            }
            RowVerdict::Gone => "Nothing left to merge".into(),
            RowVerdict::CheckingPr => "checking pull request…".into(),
            RowVerdict::Merged { pr: Some(pr) } => format!("PR #{pr} merged into {base} ✓"),
            RowVerdict::Merged { pr: None } => format!("Merged into {base} ✓"),
            RowVerdict::OpenPr { pr } => format!("PR #{pr} is still open:"),
            RowVerdict::CheckingMerge => format!("Checking merge into {base}…"),
            RowVerdict::MergedKept(text) => text,
            RowVerdict::Unconfirmed(reason) if self.merges_here() => {
                format!("Can't tell if it's merged: {reason}")
            }
            RowVerdict::Unconfirmed(reason) => {
                format!("Can't tell if it's merged: {reason} · the branch is kept")
            }
            RowVerdict::NotMerged(Some(cause)) => format!("Not merged into {base} · {cause}"),
            RowVerdict::NotMerged(None) => format!("Not merged into {base}"),
        }
    }

    /// A marked-set row: only where the task stands now.
    pub fn row_line(&self) -> String {
        let base = self.base_name();
        match self.verdict() {
            RowVerdict::Uncommitted => match self.uncommitted() {
                (count, Some(names)) => format!("{count} · {names}"),
                (count, None) => count,
            },
            RowVerdict::Gone => "nothing left to merge".into(),
            RowVerdict::CheckingPr | RowVerdict::CheckingMerge => "checking…".into(),
            RowVerdict::Merged { pr: Some(pr) } => format!("PR #{pr} merged into {base} ✓"),
            RowVerdict::Merged { pr: None } => format!("merged into {base} ✓"),
            RowVerdict::OpenPr { pr } => format!("PR #{pr} is still open"),
            RowVerdict::MergedKept(text) => text,
            RowVerdict::Unconfirmed(reason) => format!("can't tell if merged: {reason}"),
            RowVerdict::NotMerged(Some(cause)) => format!("not merged · {cause}"),
            RowVerdict::NotMerged(None) => format!("not merged into {base}"),
        }
    }

    /// How far the base is ahead of its remote, for a row that `m` merges on this machine.
    pub fn ahead_line(&self) -> Option<String> {
        let base = self.here.base.as_ref().filter(|_| self.merges_here())?;
        let ahead = base.ahead.as_ref()?;
        Some(format!("{} · m pushes nothing", ahead.line(&base.name)))
    }

    /// The row's line while `m` merges it.
    pub fn merging_line(&self) -> String {
        match (self.open_pr(), &self.here.base) {
            (None, Some(base)) => format!("Merging into {}…", base.name),
            (Some(pr), _) => format!("Merging PR #{pr} with gh…"),
            (None, None) => "Merging PR with gh…".into(),
        }
    }

    /// Why a row the card leaves alone stays as it was, for the finished card.
    pub fn unchanged_reason(&self) -> String {
        if let Some(reason) = &self.pr.merge_failed {
            return format!("merge failed: {reason}");
        }
        match self.verdict() {
            RowVerdict::Uncommitted => self.uncommitted().0,
            RowVerdict::Unconfirmed(reason) => format!("can't tell if merged: {reason}"),
            _ => "not merged".into(),
        }
    }
}

/// The `m` verb for the configured method.
pub fn merge_verb(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "merge",
        MergeMethod::Squash => "squash-merge",
        MergeMethod::Rebase => "rebase-merge",
    }
}

/// `a`, `a and b`, `a, b and c`.
pub(super) fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The tasks a line touches: named, or counted past [`NAMED_TASKS`].
pub(super) fn tasks(names: &[String]) -> String {
    if names.len() > NAMED_TASKS {
        format!("{} tasks", names.len())
    } else {
        and_list(names)
    }
}

/// `T8's branch`, `T7's and T9's branches`, or `the branches of 7 tasks`.
fn possessive(names: &[String], one: &str, many: &str) -> String {
    match names.len() {
        1 => format!("{}'s {one}", names[0]),
        count if count > NAMED_TASKS => format!("the {many} of {count} tasks"),
        _ => {
            let owners = names
                .iter()
                .map(|name| format!("{name}'s"))
                .collect::<Vec<_>>();
            format!("{} {many}", and_list(&owners))
        }
    }
}

/// What the card calls the place an agent ran, one and many: a Herdr workspace is an `agent
/// pane` like a Rex pane, and a Rex tab an `agent tab`.
type PaneNoun = (&'static str, &'static str);
const HERDR_PANE: PaneNoun = ("agent pane", "agent panes");
const REX_PANE: PaneNoun = ("agent tab", "agent tabs");

/// `close T9's agent pane`: a gone worktree's workspace, still open.
fn close_panes(names: &[String], (one, many): PaneNoun) -> String {
    format!("close {}", possessive(names, one, many))
}

/// `remove worktree, branch and agent pane`.
fn remove_list(branch: bool, pane: bool, (one, _): PaneNoun) -> String {
    let mut items = vec!["worktree".to_string()];
    if branch {
        items.push("branch".into());
    }
    if pane {
        items.push(one.into());
    }
    format!("remove {}", and_list(&items))
}

/// `its worktree, branch and agent pane`, or `their worktrees and agent panes`.
fn owned(one: bool, branch: bool, pane: bool, (single_pane, many_panes): PaneNoun) -> String {
    let noun = |single: &str, plural: &str| if one { single } else { plural }.to_string();
    let mut items = vec![noun("worktree", "worktrees")];
    if branch {
        items.push(noun("branch", "branches"));
    }
    if pane {
        items.push(noun(single_pane, many_panes));
    }
    format!("{} {}", if one { "its" } else { "their" }, and_list(&items))
}

/// `switch the project folder to main`.
fn switch_folder(row: &CleanupRow) -> String {
    let base = row.here.base.as_ref().map(|base| base.name.clone());
    format!(
        "switch the project folder to {}",
        base.unwrap_or_else(|| row.base_name())
    )
}

/// The marked set's rows sorted by what the options do to them.
#[derive(Default)]
struct Buckets {
    open: Vec<(String, u64)>,
    /// Those that `m` merges on this machine, by the base they go into.
    here: Vec<(String, Vec<String>)>,
    /// Worktrees whose branch goes too: under `m`, and under `y`.
    merged_by_m: Vec<String>,
    merged: Vec<String>,
    /// Worktrees that `m` leaves unmerged.
    other: Vec<String>,
    /// Worktrees whose branch is deleted already.
    gone: Vec<String>,
    dirty: Vec<String>,
    /// Targets without a row (no dispatch, worktree gone, can't inspect): `y` and `n` mark
    /// them done.
    extra: Vec<String>,
    /// Targets that could not be inspected: `m` leaves them unchanged.
    refused: Vec<String>,
    /// Targets with no worktree to remove whose agent pane is open: `y` and `m` close it.
    closed_panes: Vec<String>,
    /// Targets that worked in the project's own folder, which is not removed.
    in_place: Vec<String>,
    /// Those of them whose branch goes under `m`, and under `y`, and what the folder is switched
    /// to for it.
    in_place_merged_by_m: Vec<String>,
    in_place_merged: Vec<String>,
    switch_by_m: Option<String>,
    switch: Option<String>,
    /// Those of them whose branch is deleted already.
    in_place_gone: Vec<String>,
    /// `other` holds only branches known not to be merged.
    other_not_merged: bool,
    /// A tidied row still has its agent pane.
    pane: bool,
    /// The same, among the rows `m` leaves merged, among the others, and those without a branch.
    merged_pane: bool,
    other_pane: bool,
    gone_pane: bool,
    checking: bool,
}

impl CleanupPrompt {
    /// What this card calls an agent's pane.
    fn pane_noun(&self) -> PaneNoun {
        let rows = self.rows.iter().filter_map(|row| row.inspected.as_ref());
        let missing = self.bulk.iter().flat_map(|bulk| &bulk.missing);
        match agents_noun(rows.chain(missing.map(|(_, _, record)| record))) {
            "tab" | "session" => REX_PANE,
            _ => HERDR_PANE,
        }
    }

    /// The card's options, in key order `m` · `y` · `n`. None while a check or merge runs,
    /// once a run started, or after `m` went nothing on.
    pub fn options(&self) -> Vec<CleanupOption> {
        if self.merging() || self.settled.is_some() {
            return Vec::new();
        }
        let mut options = match &self.bulk {
            None => match self.rows.first() {
                Some(row) => self.single_options(row),
                None => Vec::new(),
            },
            Some(_) => self.bulk_options(),
        };
        if options.len() == 1 {
            options[0].bold = true;
        }
        options
    }

    fn single_options(&self, row: &CleanupRow) -> Vec<CleanupOption> {
        let option = |choice, text: String, bold| CleanupOption { choice, text, bold };
        let pane = row.workspace_exists;
        let noun = self.pane_noun();
        let keep = |prefix: &str| {
            option(
                CleanupChoice::Keep,
                format!("{prefix}mark done · keep everything"),
                false,
            )
        };
        let tidies = row.deletes_when_merged();
        // What `y` and `m` do to the task here, a `merged` branch going with it.
        let done = |merged: bool| {
            if !row.in_place {
                return format!("mark done · {}", remove_list(merged, pane, noun));
            }
            let mut parts = vec!["mark done".to_string()];
            if pane {
                parts.push(format!("close {}", noun.0));
            }
            if merged && tidies {
                if row.here.checked_out {
                    parts.push(switch_folder(row));
                }
                parts.push("delete the branch".into());
            } else if merged {
                parts.push("keep the branch".into());
            }
            parts.join(" · ")
        };
        let clean = |text: String, bold| option(CleanupChoice::Clean, text, bold);
        match row.verdict() {
            RowVerdict::CheckingPr => Vec::new(),
            RowVerdict::Uncommitted if row.in_place => vec![
                clean(format!("{} · keep the branch", done(false)), false),
                keep(""),
            ],
            RowVerdict::Uncommitted => vec![keep("don't merge · ")],
            RowVerdict::Gone => vec![clean(done(false), true), keep("")],
            RowVerdict::OpenPr { pr } => vec![
                option(
                    CleanupChoice::Merge,
                    format!(
                        "{} PR #{pr} to {} · {}",
                        merge_verb(self.method),
                        row.base_name(),
                        done(true)
                    ),
                    true,
                ),
                clean(
                    format!(
                        "don't merge · {} · keep the branch and the PR open",
                        done(false)
                    ),
                    false,
                ),
                keep("don't merge · "),
            ],
            RowVerdict::Merged { .. } => vec![clean(done(true), true), keep("")],
            RowVerdict::CheckingMerge => vec![
                clean(
                    format!("{} · delete the branch if merged", done(false)),
                    false,
                ),
                keep(""),
            ],
            verdict @ (RowVerdict::NotMerged(_)
            | RowVerdict::MergedKept(_)
            | RowVerdict::Unconfirmed(_)) => {
                let here = row.here.base.as_ref().filter(|_| row.merges_here());
                let unless = if here.is_some() {
                    "don't merge · "
                } else {
                    ""
                };
                let why = match verdict {
                    RowVerdict::NotMerged(_) => " (not merged)",
                    _ => "",
                };
                let merge = here.map(|base| {
                    let verb = merge_verb(self.method);
                    option(
                        CleanupChoice::Merge,
                        format!("{verb} into {} · {}", base.name, done(true)),
                        true,
                    )
                });
                let tidy = format!("{unless}{} · keep the branch{why}", done(false));
                merge
                    .into_iter()
                    .chain([clean(tidy, false), keep(unless)])
                    .collect()
            }
        }
    }

    fn buckets(&self) -> Buckets {
        let mut buckets = Buckets {
            other_not_merged: true,
            ..Buckets::default()
        };
        // Named after those with a pull request, whatever order the rows are in.
        let (mut merged_here, mut merged_before) = (Vec::new(), Vec::new());
        for row in &self.rows {
            let name = format!("T{}", row.number);
            let verdict = row.verdict();
            let here = row.here.base.as_ref().filter(|_| row.merges_here());
            if let Some(base) = here {
                let into = buckets.here.iter_mut().find(|(name, _)| *name == base.name);
                match into {
                    Some((_, names)) => names.push(name.clone()),
                    None => buckets.here.push((base.name.clone(), vec![name.clone()])),
                }
            }
            if let RowVerdict::OpenPr { pr } = verdict {
                buckets.open.push((name.clone(), pr));
            }
            let is_merged = matches!(verdict, RowVerdict::Merged { .. });
            let merged_by_m =
                is_merged || here.is_some() || matches!(verdict, RowVerdict::OpenPr { .. });
            buckets.checking |=
                matches!(verdict, RowVerdict::CheckingPr | RowVerdict::CheckingMerge);
            if row.in_place {
                if row.workspace_exists {
                    buckets.closed_panes.push(name.clone());
                }
                if verdict == RowVerdict::Gone {
                    buckets.in_place_gone.push(name.clone());
                }
                let switch = row.here.checked_out.then(|| switch_folder(row));
                if merged_by_m && row.deletes_when_merged() {
                    buckets.in_place_merged_by_m.push(name.clone());
                    buckets.switch_by_m = buckets.switch_by_m.take().or(switch.clone());
                }
                if is_merged && row.deletes_when_merged() {
                    buckets.in_place_merged.push(name.clone());
                    buckets.switch = buckets.switch.take().or(switch);
                }
                buckets.in_place.push(name);
                continue;
            }
            let pane = !matches!(verdict, RowVerdict::Uncommitted) && row.workspace_exists;
            buckets.pane |= pane;
            if is_merged {
                buckets.merged.push(name.clone());
            }
            match verdict {
                RowVerdict::Uncommitted => buckets.dirty.push(name),
                RowVerdict::CheckingPr | RowVerdict::CheckingMerge => {}
                RowVerdict::Gone => {
                    buckets.gone_pane |= pane;
                    buckets.gone.push(name);
                }
                _ if merged_by_m => {
                    buckets.merged_pane |= pane;
                    match (here, is_merged) {
                        (Some(_), _) => merged_here.push(name),
                        (_, true) => merged_before.push(name),
                        _ => buckets.merged_by_m.push(name),
                    }
                }
                _ => {
                    buckets.other_pane |= pane;
                    buckets.other_not_merged &= matches!(verdict, RowVerdict::NotMerged(_));
                    buckets.other.push(name);
                }
            }
        }
        buckets.merged_by_m.extend(merged_here);
        buckets.merged_by_m.extend(merged_before);
        if let Some(bulk) = &self.bulk {
            buckets.extra.extend(bulk.plain.iter().cloned());
            buckets
                .extra
                .extend(bulk.missing.iter().map(|(_, name, _)| name.clone()));
            buckets
                .refused
                .extend(bulk.refused.iter().map(|(_, name, _)| name.clone()));
            buckets
                .closed_panes
                .extend(bulk.missing_panes.iter().cloned());
            buckets.extra.extend(buckets.refused.iter().cloned());
        }
        buckets
    }

    fn bulk_options(&self) -> Vec<CleanupOption> {
        let b = self.buckets();
        let noun = self.pane_noun();
        if b.checking {
            return Vec::new();
        }
        let total = b.merged_by_m.len()
            + b.in_place.len()
            + b.other.len()
            + b.gone.len()
            + b.dirty.len()
            + b.extra.len();
        let done_phrase = |names: &[String]| {
            if names.len() == total && total > 1 {
                format!("mark all {total} done")
            } else {
                format!("mark {} done", tasks(names))
            }
        };
        let mut options = Vec::new();
        let merges = !b.open.is_empty() || !b.here.is_empty();
        if merges {
            let prs = if b.open.len() > NAMED_TASKS {
                format!("{} PRs", b.open.len())
            } else {
                and_list(
                    &b.open
                        .iter()
                        .map(|(name, pr)| format!("PR #{pr} ({name})"))
                        .collect::<Vec<_>>(),
                )
            };
            // One group per kind of task, each saying all `m` does to it.
            let verb = merge_verb(self.method);
            let mut parts = Vec::new();
            if !b.open.is_empty() {
                parts.push(format!("{verb} {prs}"));
            }
            for (base, names) in &b.here {
                parts.push(format!("{verb} {} into {base}", tasks(names)));
            }
            for (names, branch, pane) in [
                (&b.merged_by_m, true, b.merged_pane),
                (&b.gone, false, b.gone_pane),
            ] {
                if !names.is_empty() {
                    parts.push(format!(
                        "{}, remove {}",
                        done_phrase(names),
                        owned(names.len() == 1, branch, pane, noun)
                    ));
                }
            }
            if !b.other.is_empty() {
                let one = b.other.len() == 1;
                parts.push(format!(
                    "{}, remove {}, keep {} {}{}",
                    done_phrase(&b.other),
                    owned(one, false, b.other_pane, noun),
                    if one { "its" } else { "their" },
                    if one { "branch" } else { "branches" },
                    if b.other_not_merged {
                        " (not merged)"
                    } else {
                        ""
                    }
                ));
            }
            let plain = b
                .extra
                .iter()
                .filter(|name| !b.refused.contains(name))
                .cloned()
                .collect::<Vec<_>>();
            let plain = [b.in_place.clone(), plain].concat();
            if !plain.is_empty() {
                parts.push(done_phrase(&plain));
            }
            parts.extend(b.switch_by_m.clone());
            if !b.in_place_merged_by_m.is_empty() {
                let names = &b.in_place_merged_by_m;
                parts.push(format!(
                    "delete {}",
                    possessive(names, "branch", "branches")
                ));
            }
            if !b.closed_panes.is_empty() {
                parts.push(close_panes(&b.closed_panes, noun));
            }
            let unchanged = [b.dirty.clone(), b.refused.clone()].concat();
            if !unchanged.is_empty() {
                parts.push(format!("{} unchanged", tasks(&unchanged)));
            }
            options.push(CleanupOption {
                choice: CleanupChoice::Merge,
                text: parts.join(" · "),
                bold: true,
            });
        }
        let tidy = [b.merged_by_m.clone(), b.other.clone(), b.gone.clone()].concat();
        if !tidy.is_empty() || !b.in_place.is_empty() {
            let done = [tidy.clone(), b.in_place.clone(), b.extra.clone()].concat();
            let mut parts = Vec::new();
            if merges {
                parts.push("don't merge".to_string());
            }
            parts.push(done_phrase(&done));
            let one = tidy.len() == 1;
            let things = match (one, b.pane) {
                (true, true) => format!("worktree and {}", noun.0),
                (true, false) => "worktree".to_string(),
                (false, true) => format!("worktrees and {}", noun.1),
                (false, false) => "worktrees".to_string(),
            };
            if !tidy.is_empty() {
                parts.push(if tidy == done {
                    format!("remove {} {things}", if one { "its" } else { "their" })
                } else if one {
                    format!("remove {}'s {things}", tidy[0])
                } else if tidy.len() > NAMED_TASKS {
                    format!("remove the {things} of {} tasks", tidy.len())
                } else {
                    format!(
                        "remove {} {things}",
                        and_list(
                            &tidy
                                .iter()
                                .map(|name| format!("{name}'s"))
                                .collect::<Vec<_>>()
                        )
                    )
                });
            }
            parts.extend(b.switch.clone());
            let deleted = [b.merged.clone(), b.in_place_merged.clone()].concat();
            if !deleted.is_empty() {
                parts.push(format!(
                    "delete {}",
                    possessive(&deleted, "branch", "branches")
                ));
            }
            let kept = [b.merged_by_m, b.other, b.in_place.clone()]
                .concat()
                .into_iter()
                .filter(|name| !deleted.contains(name) && !b.in_place_gone.contains(name))
                .collect::<Vec<_>>();
            if !kept.is_empty() {
                parts.push(format!("keep {}", possessive(&kept, "branch", "branches")));
            }
            if !b.closed_panes.is_empty() {
                parts.push(close_panes(&b.closed_panes, noun));
            }
            if !b.dirty.is_empty() {
                parts.push(format!("{} unchanged", tasks(&b.dirty)));
            }
            options.push(CleanupOption {
                choice: CleanupChoice::Clean,
                text: parts.join(" · "),
                bold: !merges && !deleted.is_empty(),
            });
        }
        let everyone = [tidy, b.in_place, b.dirty.clone(), b.extra.clone()].concat();
        options.push(CleanupOption {
            choice: CleanupChoice::Keep,
            text: format!("{} · keep everything", done_phrase(&everyone)),
            bold: false,
        });
        options
    }
}

impl OptionCard for CleanupPrompt {
    type Choice = CleanupChoice;

    fn options(&self) -> Vec<CleanupOption> {
        CleanupPrompt::options(self)
    }

    fn selector(&self) -> &OptionSelector<CleanupChoice> {
        &self.selector
    }

    fn selector_mut(&mut self) -> &mut OptionSelector<CleanupChoice> {
        &mut self.selector
    }

    fn scroll_follow(&mut self) -> (&mut usize, &mut bool) {
        (&mut self.scroll, &mut self.follow)
    }

    /// While a lookup still runs the card shows no option, yet `y` and `n` work as before it
    /// landed.
    fn accepts(&self, choice: CleanupChoice) -> bool {
        if self.merging() || self.settled.is_some() {
            return false;
        }
        let options = self.options();
        if options.is_empty() {
            return match choice {
                CleanupChoice::Merge => false,
                CleanupChoice::Clean => self.can_clean_any(),
                CleanupChoice::Keep => true,
            };
        }
        options.iter().any(|option| option.choice == choice)
    }
}
