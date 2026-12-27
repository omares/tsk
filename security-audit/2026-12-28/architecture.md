# Architecture (delta 2026-12-28)

tsk is a terminal task board for one operator and the agents they run. This delta (`d5b1e7f`..`1162f475`) splits the old `src/` monolith into a Cargo workspace and adds one board on several machines: Home runs `tsk serve`, paired devices `tsk join`, and runners launch agents only from an owner-signed manifest. Store format is 10. There is still no account system. The operator's state directory is the trust boundary with other OS users. Task text is untrusted at the terminal: `terminal_text` rewrites C0 controls before most paints.

No repository threat model exists. Assumed attackers: a tailnet or SSH peer without a pairing secret; a paired device below Owner; another OS user on the same machine; a directory name the operator opens as a Git project. Tailscale ACLs, Funnel, SSH host keys, and Windows DACLs are deployment facts.

Prior run: `security-audit/2026-11-18` at `82fddc5f`, source `d5b1e7f`. No confirmed finding was carried. Two `needs_validation` leads are rechecked: `ui.paint.project-basename.c0` and `windows-state-dir-acl`. Paths moved from `src/` into crates.

## Stack and execution

Rust workspace (`tsk-domain`, `tsk-store`, `tsk-transport`, `tsk-dispatch`, `tsk-cli`, `tsk-tui-ui`) plus the root `tsk` binary. TLS 1.3 via rustls/graviola. Pairing uses a SCRAM-like HMAC exchange (`crates/tsk-transport/src/auth.rs`). The HTTPS listener binds loopback; Tailscale Serve is the documented terminator. SSH join runs remote `tsk serve --stdio`. Offline `cargo test` is the natural check. This host has cargo 1.83.0, the crate pins 1.96.0, and there is no crate registry or `target/`. A build would fetch crates and a toolchain, which this run forbids. User namespaces can drop the network. Target-controlled execution is blocked. Scratch files are not evidence.

Comparable shapes in source: SCRAM (RFC 5802) without password hashing; HTTP `Upgrade: tsk-link`; JSON-RPC frames; Tailscale Serve; SSH stdio.

## New entry surfaces

HTTPS upgrade (`crates/tsk-transport/src/upgrade/listen.rs` `check`) refuses Funnel, `Origin`, a foreign Host, a body, and a path other than `/v1/link`. Auth frames are capped at 4 KiB; later frames at 64 MiB. Pairing codes live 10 minutes and 5 attempts (`crates/tsk-store/src/devices.rs`). Home stores token digests only. Device secrets live in `home.json`; runner secrets in `runner.json`; the owner Ed25519 seed in `owner-key.json`. Those secret files go through `write_secret_file` and, on Windows, `create_owner_only_file`.

Board RPC (`crates/tsk-cli/src/cli/serve/rpc/`) re-reads the device on every call, filters worker views, and judges mutations by role. `change` and `replay` share that path. Offline spool files on a joined machine replay through `replay`. Runners attach on a separate claim and serve Exec RPC. Launch, clean, and merge-pr require a signed manifest verified against local `runner-trust.json`. Home talks to a runner through a loopback door whose secret is in `runner-door-*.json`.

`tsk.json` still uses `create_private_file`, which sets no Windows DACL. The state directory still uses `create_dir_all` with Unix `0700` only.

## Carried leads

`ui.paint.project-basename.c0`: `ProjectNames::name` still returns `project_basename` when untitled (`crates/tsk-domain/src/scope.rs`). `task_header_state` still copies that name. `draw_task_column` still puts the state in a Span without `present_line`. `bound_line` still returns a fitting line unchanged. Group headers still paint `group.label` through `paint_group_header` with no `terminal_text`. Ratatui tty bytes remain unobserved.

`windows-state-dir-acl`: secret files now get a protected owner-only DACL on Windows. `tsk.json` and the state directory still do not. Whether a second non-admin account can read `tsk.json` is still an OS fact. This host is Linux.

## Companions

WEB-PROTOCOL-AND-AUTH for the HTTPS upgrade and Host/Origin checks. PROTOCOLS-RPC-AND-MESSAGING for pairing, board RPC, replay, and runner Exec. DESKTOP-MOBILE-AND-LOCAL-IPC for the state directory, secret files, and the loopback door. DATA-ISOLATION-AND-LIFECYCLE for store v10, backup exclusion of secrets, and device revocation. RESOURCE-EXHAUSTION for pre-auth and frame limits. CLIENT-SIDE for the moved board demo and new CSP. SUPPLY-CHAIN for CI/release workflow edits. Memory-safety and LLM companions do not match a new boundary: the transport parsers are safe Rust with explicit caps, and agent prompts stay on the launching machine.

## Starting paths

`crates/tsk-transport/src/upgrade/listen.rs`, `crates/tsk-transport/src/auth.rs`, `crates/tsk-transport/src/ssh.rs`, `crates/tsk-cli/src/cli/serve/`, `crates/tsk-cli/src/cli/join.rs`, `crates/tsk-cli/src/cli/runner.rs`, `crates/tsk-cli/src/cli/home/`, `crates/tsk-store/src/devices.rs`, `crates/tsk-store/src/signing.rs`, `crates/tsk-store/src/spool.rs`, `crates/tsk-store/src/fsperm.rs`, `crates/tsk-store/src/fsperm/owner_only.rs`, `crates/tsk-store/src/store.rs`, `crates/tsk-dispatch/src/dispatch/exec/`, `crates/tsk-tui-ui/src/ui/render/`, `crates/tsk-domain/src/scope.rs`, `site/vercel.json`, `site/src/scripts/board-demo.js`, `.github/workflows/`.

No dependency advisory check ran: the user did not approve a network OSV lookup. Context outside the repository: none.
