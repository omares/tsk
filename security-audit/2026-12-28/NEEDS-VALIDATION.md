# Needs validation

Neither lead is a confirmed vulnerability. Neither has a severity. The multi-machine delta did not close them. Secret-file DACLs on Windows do not cover `tsk.json`.

## Untitled project folder name reaches a fitting Span

Fingerprint: `ui.paint.project-basename.c0`.

An untitled project's folder name can contain a C0 scalar on Unix. `ProjectNames::name` returns that folder name when no title is stored. The wide task-column state and the project group header place it in a Span. When the line fits, `bound_line` returns the spans unchanged, so `terminal_text` does not run, and `put_line_at` renders the line. Paths moved from `src/` into crates. The control flow is the same.

Lower-trust starting point: a directory name the operator opens as a Git project.

Boundary: terminal presentation of that name on the board.

Possible result: a control scalar reaches the tty from a fitting Span. Whether ratatui emits that scalar was not observed.

### Trace

1. `crates/tsk-domain/src/scope.rs:417` `ProjectNames::name`. With no title, the name is `project_basename`.
2. `crates/tsk-domain/src/queue.rs:1706` `group_key`. A project group label is `names.name(path)`.
3. `crates/tsk-tui-ui/src/ui/board/draw/verbs.rs:610` `task_header_state`. The state string includes that project name.
4. `crates/tsk-tui-ui/src/ui/render/projects_index.rs:503` `paint_group_header`. The group word is its own Span.
5. `crates/tsk-tui-ui/src/ui/render/frame.rs:272` `draw_task_column`. The state is a Span. `present_line` is applied to the title, not the state.
6. `crates/tsk-tui-ui/src/ui/render/primitives.rs:242` `bound_line`. A fitting line is returned as-is.
7. `crates/tsk-tui-ui/src/ui/render/primitives.rs:26` `put_line_at`. The line is painted. This repository does not show the tty bytes.

### Blocker

Ratatui's tty backend is not in this workspace. This host cannot compile the crate, so no pty capture was taken.

### Resolution

Local, with crates already cached and a pty: create a Unix directory whose name contains U+001B, initialize a Git repository there, open it as an untitled project, add a task, and use a wide frame with project grouping. Capture the task-column state cell and the project group-header cell while both lines fit. Compare those bytes with the visible escape `terminal_text` would emit. Repeat with the column narrower than the state line. Do not point this at another person's directory.

`project_option_label` already calls `terminal_text` on a folder name. The header and the group header do not use that helper.

## Windows state files inherit the parent directory DACL

Fingerprint: `windows-state-dir-acl`.

On Windows, `default_state_dir` selects `LOCALAPPDATA\tsk` or `USERPROFILE\.tsk`. `ensure_private_dir` creates that directory with `create_dir_all`. Mode `0700` and file mode `0600` are compiled only for Unix. `tsk.json` is written through `create_private_file`. Secret files now use `create_owner_only_file`, which sets a protected owner-only DACL on Windows. That path does not cover `tsk.json` or the state directory.

Lower-trust starting point: another OS account on the same Windows machine.

Boundary: read of the operator's state directory.

Possible result: that account can read `tsk.json` if the inherited DACL allows it.

### Trace

1. `crates/tsk-store/src/store.rs:1688` `default_state_dir`. On Windows, selects `LOCALAPPDATA\tsk` when that variable is set, otherwise `USERPROFILE\.tsk`.
2. `crates/tsk-store/src/fsperm.rs:39` `ensure_private_dir`. Creates a missing directory with `create_dir_all`. Mode `0700` is applied only on Unix.
3. `crates/tsk-store/src/fsperm.rs:441` `tighten_file`. Off Unix the function discards the path.

### Blockers

The inherited DACL is an operating-system fact. Source cannot show whether a second non-admin account has an allow entry on the state directory or `tsk.json`.

This host is Linux, so that DACL was not observed and the Windows path was not executed.

### Resolution

Local, on a Windows machine the owner controls: create the default state directory with `tsk`, record `icacls` for the directory and `tsk.json`, compare with a secret file, and try to read `tsk.json` from a second non-admin account.

On an installed Windows copy: record `Get-Acl` for that directory and `tsk.json`, and whether a second non-admin account can read them. Do not test against another person's profile.
