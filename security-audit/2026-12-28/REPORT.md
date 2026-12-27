# Security delta audit, 2026-12-28

Scoped standard pass of `smarzban/tsk` at `1162f475f4781454fa99177367dffe8283b28f62`. The range is `d5b1e7f3cef1d7f70569573c99b52e928f70811f..1162f475f4781454fa99177367dffe8283b28f62` (workspace split, store format 10, `tsk serve` / `tsk join`, pairing, HTTPS upgrade, runners, offline sync, and later CI and site changes) plus the code those commits touch. Budget was unset. Agent invocations: four reconnaissance, eight hunters across two waves, three critics, five Phase 3 attempts (two discarded as malformed, three accepted), three Phase 5 attempts (one discarded as prose-wrapped, two accepted). Execution policy was sandboxed source and local only. This host can drop the network with a user namespace, and `cargo` 1.83.0 is installed, but the crate pins 1.96.0 and there is no crate registry or `target/`. A build would fetch crates and a toolchain, so target-controlled execution did not run. Scratch files were not used as evidence.

This is a partial pass. Prior out-of-scope units whose surfaces this delta did not reopen stay out of scope. No dependency advisory lookup ran.

Prior run: `security-audit/2026-11-18` at `82fddc5f`, source `d5b1e7f`. No same-source confirmed finding was carried. Both carried `needs_validation` leads were re-checked. `ui.paint.project-basename.c0` still matches after the move into `crates/tsk-tui-ui` and `crates/tsk-domain`. `windows-state-dir-acl` changed in part: secret files now get a Windows owner-only DACL, while `tsk.json` and the state directory still do not. This host is Linux, so the inherited DACL was not observed.

The post-wave critic after wave 1 named nine missing units. Wave 2 covered them. The wave-2 critic and the final-clean critic each returned no missing in-scope unit and no reassignment.

## Posture

The new Home link authenticates paired devices before board RPC, judges mutations by role, and requires an owner-signed manifest before a runner launches, cleans, or merges. HTTPS upgrade refuses Funnel, browser Origin, and a foreign Host, and binds loopback. No new confirmed vulnerability was established. Two earlier leads stay unresolved because the decisive fact is outside this host.

## Confirmed findings

None.

## Needs validation

| Lead | Trace | Blocker | Next check |
| --- | --- | --- | --- |
| Untitled project folder name reaches a fitting Span | `ProjectNames::name` to `task_header_state` and `group_key`, then `bound_line` and `put_line_at` | Ratatui tty bytes are not in the tree, and this host cannot compile the crate | With a cached toolchain and a pty, open an untitled project whose folder name contains U+001B and compare fitting header and group-header cells with the escaped form |
| Windows state files inherit the parent DACL | `default_state_dir` to `create_dir_all` and `create_private_file` for `tsk.json` | Inherited DACL is an OS fact; this host is Linux. Secret files now set a DACL; `tsk.json` still does not | On Windows, create the default state directory with `tsk` and record whether a second non-admin account can read `tsk.json` |

These are not confirmed vulnerabilities and have no severity.

## Hardening and patterns that held

- Pairing stores digests only. The SCRAM-like exchange binds HTTPS authority. SSH join does not disable OpenSSH host-key checks.
- Board RPC re-reads the device on every call. Workers see only their own tasks. Replay uses the same `may_make` and `judge` path as live `change`.
- Runner launch, deliver, clean, and merge-pr verify a signed manifest against local trust keys. The loopback door requires its secret.
- Git backup writes `tsk.json`, sanitized `config.toml`, and `machine.toml`. Device tokens and the owner key stay out.
- Unix state creates still use `0700` and `0600` after the crate move. Store format 10 refuses newer documents.
- The board demo still escapes text before `innerHTML`. `site/vercel.json` declares CSP and HSTS. Whether Vercel applies those headers is a hosting fact.
- CI workflows in this delta keep `contents: read` on pull requests.

## Coverage

| Status | Count |
| --- | --- |
| covered | 26 |
| candidate | 2 |
| blocked | 0 |
| deferred | 0 |
| out of scope | 46 |

The two candidate units are the carried leads above. Final critic: stop, no accepted gap inside this delta.
