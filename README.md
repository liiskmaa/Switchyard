<p align="center">
  <img src="apps/desktop/src-tauri/icons/128x128.png" width="96" height="96" alt="Switchyard icon">
</p>

<h1 align="center">Switchyard</h1>

<p align="center">
  A local-first desktop app for running native AI coding agents side by side on your repositories.<br>
  Each agent works in its own Git worktree, and every tool request is checked against your policies: shell commands and file changes ask you unless a rule says otherwise.
</p>

<p align="center">
  <img alt="Status: pilot prepared" src="https://img.shields.io/badge/status-pilot%20prepared-orange">
  <img alt="Platform: macOS" src="https://img.shields.io/badge/platform-macOS-lightgrey">
  <img alt="Rust 1.99" src="https://img.shields.io/badge/rust-1.99-b7410e">
  <img alt="Tauri 2" src="https://img.shields.io/badge/tauri-2-24c8db">
  <img alt="License: FSL-1.1-MIT" src="https://img.shields.io/badge/license-FSL--1.1--MIT-blue">
</p>

---

Switchyard orchestrates the agents' **own CLIs**: Claude Code and OpenAI Codex. It is not
an agent and doesn't call model APIs. A long-running Rust process, **Switchyard Core**, supervises
the agent processes, keeps a durable journal of everything they do, and puts you in control of
every action that matters. The desktop app is a client: closing it never stops your agents.

> **Pilot status.** A restricted pilot is prepared but not started. Its restrictions:
> - Intel Macs only. Apple Silicon isn't verified yet.
> - Supported agents are Claude Code (verified 2.1.337) and Codex (`codex-cli` 0.166.0). The Gemini
>   adapter is experimental and not supported.
> - The macOS app is not code-signed and is handed to pilot users directly.
> - Use repositories without production secrets or confidential client data.
>
> See the [pilot guide](docs/pilot/README.md).

## What works today

- **Native Claude Code sessions,** driven over Claude Code's streaming JSON protocol:
  - live output and tool activity;
  - interrupt, stop and resume;
  - verified against `claude` 2.1.322, and re-verified with 2.1.337 (the current pilot version).
- **Native Codex sessions,** driven through Codex's own app-server (JSON-RPC over stdio):
  - live output, commands and patches as tool activity, token usage;
  - interrupt, stop and resume of the same Codex thread;
  - verified against `codex-cli` 0.166.0. Codex's `app-server` is marked experimental by the CLI.
  - Every Codex command and patch is sent to Switchyard for a decision. Codex reads files with
    shell commands, so its reads ask too, unless a shell rule allows the exact command.
  - **An approved Codex command is not confined to the workspace:** Codex does not apply its own
    filesystem sandbox to approved commands, so an approval is as strong as running the command
    yourself. Image viewing, interactive programs and sub-agents are unavailable. Only `codex-cli`
    0.166.0 runs without an explicit opt-in. See
    [Codex integration](docs/architecture/codex-integration.md#security-boundary).
- **Central approvals and policies.** Every tool request from an agent goes through Switchyard:
  - **By default:** reads and searches inside the workspace run without asking; every shell
    command and file change is a pending request you approve or deny; unknown tools are blocked.
  - **Per project or workspace,** you can allow a path ("edits under `docs/`") or one exact command
    (`cargo test`), make reads ask, or block things. When rules disagree, the most restrictive one
    wins.
  - **Auto mode** (per project, off by default): file changes and any shell command inside the
    workspace run without asking; outside paths, `.git`, background commands, review sessions and
    your Ask/Block rules still apply ([ADR 0037](docs/decisions/0037-policy-auto-mode.md)).
  - Requests expire as **denials**, never approvals. Approving one request never creates a rule.
  - Every decision is recorded with the rule revision and the reason.
- **Workspace isolation:**
  - Each session runs in its own Git worktree on its own `switchyard/<id>` branch, stored outside
    your repository.
  - Several agents can work on the same project at once without touching each other's files, or
    your checkout.
- **Safe workspace lifecycle:**
  - Workspaces outlive sessions.
  - Archiving keeps files.
  - Cleanup is explicit: it shows what would be deleted, refuses when there is uncommitted or
    untracked work, asks you to confirm the exact state you reviewed, and keeps the branch.
- **Crash-safe by design:**
  - SQLite (WAL) event journal.
  - Agents are never orphaned.
  - After a Core crash, workspaces and their changes are preserved and nothing restarts on its own.
- **Observed file changes:** real filesystem events per workspace, kept separate from what the
  agent says it did.
- **Tasks across agents** (milestone 6):
  - Tasks are durable work with dependencies (cycles are refused) and acceptance criteria. They
    are independent of any session.
  - Assign a task to Claude Code or Codex to **investigate**, **implement** or **review** it. Core
    starts or resumes the session and sends it a versioned task context.
  - Agents answer with a structured `switchyard-report` block, which Core records as messages,
    findings and proposed subtasks. **A report never authorizes anything.** You complete tasks,
    approve proposed subtasks (as drafts) and decide every tool request as before.
  - **Reviewers work read-only:** file changes are blocked in a review session and every command
    asks you. The workspace is scanned before and after the review; if it changed, the verdict is
    recorded as blocked.
  - Task history is journaled and recovers after a Core restart.
  - Limits: a report after more than 8 KB of final text is lost, agents can ignore the format,
    approved review commands run with your permissions, the workspace scan does not see changes
    outside the workspace, one task per workspace, and nothing is scheduled or merged
    automatically. See [Tasks: known limitations](docs/architecture/tasks.md#known-limitations).

> **Isolation is about source trees, and policies are about what Switchyard answers; neither is a
> sandbox.** An allowed or approved shell command runs with your user's permissions and can reach
> files outside its workspace. Approve, and write rules, accordingly.

- **Change integration** (milestone 7):
  - Deliver reviewed work from a workspace into a branch. Switchyard shows the actual commits,
    files and patch from Git.
  - It commits the agent's work in the workspace on your request, and updates the workspace from the
    target. Conflicts are resolved in the workspace, never on the target.
  - It runs your project's validation commands through the policy for the exact source commit.
  - Only when you approve the exact source and target commits does it create a merge commit and
    move the target branch (compare-and-swap, or a fast-forward of your clean checkout). Your
    uncommitted work is never overwritten.
  - Nothing is pushed or deployed. Every step is journaled and recovers after a restart. See
    [Integrations](docs/architecture/integrations.md).

- **Workflows and agent teams** (milestone 8):
  - **Engineering workflow:** carries a task through reasoning, coding with tests, Switchyard's own
    test run, a read-only review and delivery. It stops for you wherever a decision is needed.
  - **Agent team:** a lead agent plans members, subtasks and scopes. Core checks every plan against
    your limits; supervisors check members' work against Git.
  - **Supervision:** a watchdog and an independent goal check report stalls and drift. Mission
    Control shows who works on what and why, and lets you retry, cancel, reassign or interrupt a
    member's work. Only actions Core allows are offered.
  - Full team runs to delivery are verified with scripted test agents. With real models, a real
    lead reviewing a real analyst's report is verified. See [Workflows](docs/architecture/workflows.md)
    and [Organizations](docs/architecture/organizations.md).

Not yet: pushing or remote delivery, OS-level sandboxing, Codex sub-agents (denied), and agents
creating or assigning tasks themselves (they can only propose).
See the [architecture overview](docs/architecture/overview.md).

## How it fits together

```text
┌──────────────────────────┐   Unix socket    ┌───────────────────────────────────────────┐
│ Switchyard Desktop       │   (0600, JSON    │ Switchyard Core (long-running)            │
│ Tauri 2 · React 19       │◄────lines)──────►│  projects · workspaces · sessions         │
│ a client, nothing more   │                  │  tasks · approvals · journal (SQLite WAL) │
└──────────────────────────┘                  │        │ supervises                       │
                                              │        ▼                                  │
                                              │  claude -p (stream-json)  cwd = worktree  │
                                              │  codex app-server         cwd = worktree  │
                                              └───────────────────────────────────────────┘
Project (your repo) ──► Workspaces (Core-owned worktrees, one branch each) ──► Sessions (one live per workspace)
```

## Requirements

- macOS 11 or later. The Core crates also build on Linux; the desktop app targets macOS.
- [Rust](https://rustup.rs) 1.99.1. It's pinned in `rust-toolchain.toml` and rustup installs it
  automatically.
- Node `^22.12` or `≥ 24` (the repo has an `.nvmrc`: `nvm use`), and npm `≥ 11` (`npm i -g npm@11`).
- Git and the Xcode Command Line Tools.
- For agent sessions, either or both of:
  - the [Claude Code](https://docs.anthropic.com/en/docs/claude-code) CLI, logged in
    (`claude auth login`);
  - the [Codex](https://developers.openai.com/codex) CLI, logged in (`codex login`).

  Switchyard uses your existing logins and never stores credentials. **Agents** shows what was
  detected, the version each adapter was verified against, and which capabilities each supports.

## Quick start

```sh
git clone https://github.com/liiskmaa/Switchyard.git
cd Switchyard
npm install
npm run dev          # builds Core, then launches the desktop app (Core starts automatically)
```

New to Switchyard? Read the [user guide](docs/user-guide.md).

Then:

1. **Projects → Add repository** and pick a local Git repository.
2. **New workspace.** Switchyard creates a worktree and branch for it, leaving your checkout alone.
3. **Start Claude Code here** or **Start Codex here,** optionally with a first task.
4. Watch it work under **Agents**, and answer permission requests under **Approvals** or inline.
   Under **Policies**, decide what may run without asking.
5. When you're done: **Archive** the workspace, then **Clean up…** once its work is committed.

To try it without touching your real data, use a separate data directory:

```sh
SWITCHYARD_DATA_DIR=/tmp/sy-dev npm run dev
```

A release bundle with Core embedded as a sidecar is built with `npm run build`; it produces
`target/release/bundle/macos/Switchyard.app` (not code-signed).
- Build with `CARGO_TARGET_DIR` unset: the sidecar step copies Core from `target/release`
  regardless of that variable.
- For builds you hand to anyone, follow the [release procedure](docs/pilot/release-procedure.md).
  It builds from a clean export of one commit and records a manifest with the binaries' hashes.

## Development

```sh
npm test             # cargo test --workspace + vitest
npm run lint         # rustfmt --check, clippy -D warnings, tsc --noEmit (strict)
cargo test -p switchyard-core --test workspaces   # one integration suite
cargo run -p switchyard-core -- --log-format text # run Core by itself; the app will connect to it
```

- The tests use real temporary Git repositories and deterministic fake Claude and Codex CLIs
  built from recorded sessions, so they need no network and no account.
- The test harness refuses to start a Core whose agent executable is not a fake, so the ordinary
  suite cannot reach a real CLI. Opt-in tests drive the **real** CLIs and make a few small model
  requests (counted against your plan's usage with a subscription login, billed only with an API key);
  the variable must be exactly `1`:

  ```sh
  SWITCHYARD_REAL_CLAUDE=1 cargo test -p switchyard-core --test real_claude -- --ignored --nocapture
  SWITCHYARD_REAL_CODEX=1 cargo test -p switchyard-core --test real_codex -- --ignored --nocapture
  SWITCHYARD_REAL_CLAUDE=1 SWITCHYARD_REAL_CODEX=1 cargo test -p switchyard-core --test real_tasks -- --ignored --nocapture
  SWITCHYARD_REAL_CLAUDE=1 SWITCHYARD_REAL_CODEX=1 cargo test -p switchyard-core --test real_integration -- --ignored --nocapture
  ```

### Configuration

| Variable | Default | Purpose |
|----------|---------|---------|
| `SWITCHYARD_DATA_DIR` | `~/Library/Application Support/Switchyard` | Database, socket, logs, and `workspaces/` (worktrees) |
| `SWITCHYARD_SOCKET` | `<data dir>/core.sock` | Socket path (max 103 bytes) |
| `SWITCHYARD_CORE_BIN` | `switchyard-core` next to the desktop executable | Core executable the desktop launches |
| `SWITCHYARD_AUTO_LAUNCH_CORE` | `1` | `0` stops the desktop from starting Core |
| `SWITCHYARD_GIT` | `git` on `PATH` | Git executable used by Core |
| `SWITCHYARD_CLAUDE_BIN` | `claude` on `PATH`, then common install locations | Claude Code executable |
| `SWITCHYARD_CODEX_BIN` | `codex` on `PATH`, then common install locations | Codex executable |
| `SWITCHYARD_ALLOW_UNTESTED_CODEX` | unset | `1` runs a Codex version other than the verified 0.166.0 (recorded as a warning) |
| `SWITCHYARD_APPROVAL_TIMEOUT_SECS` | `900` | Pending permission requests are denied after this long |
| `SWITCHYARD_LOG` | `info` | `tracing` filter |

Core CLI: `switchyard-core [--data-dir PATH] [--socket PATH] [--log-format text|json] [--version]`.

### Repository layout

```text
apps/desktop/                Tauri 2 app: React UI (src/) and the Rust bridge to Core (src-tauri/)
crates/switchyard-core/      Core executable: lifecycle, IPC server, workspaces, agent sessions
crates/switchyard-workspaces/ Workspace lifecycle, naming and cleanup-safety rules (no I/O)
crates/switchyard-integrations/ Integration lifecycle, preflight blockers, validation rules (no I/O)
crates/switchyard-tasks/     Task lifecycle, dependency graph, report parser, task context (no I/O)
crates/switchyard-policy/    Approval policy: operations, rules, deterministic evaluation (no I/O)
crates/switchyard-agents/    Agent model, process supervision, Claude Code and Codex adapters
crates/switchyard-git/       Git CLI: inspection and worktree management
crates/switchyard-protocol/  Versioned wire protocol (Rust); mirrored in apps/desktop/src/types
crates/switchyard-events/    Event types, journal trait, event bus
crates/switchyard-storage/   SQLite, migrations, repositories
crates/switchyard-client/    Async protocol client (desktop and tests)
migrations/                  SQL migrations, embedded into Core
docs/                        Architecture, ADRs, protocol specs
```

## Documentation

- **[User guide (start here)](docs/user-guide.md)**: how to use Switchyard, every setting, every use case
- **[Pilot guide](docs/pilot/README.md)**: the supported configuration, installation, limits and
  feedback for pilot users
  - [Release procedure](docs/pilot/release-procedure.md)
  - [Prerequisites](docs/pilot/prerequisites.md)
  - [30-day validation plan](docs/pilot/validation-plan.md)
- [Architecture overview](docs/architecture/overview.md)
- [Workspaces: lifecycle, isolation, cleanup](docs/architecture/workspaces.md)
- [Approval policies](docs/architecture/policies.md)
- [Tasks and multi-agent collaboration](docs/architecture/tasks.md)
- [Change integration](docs/architecture/integrations.md)
- [Database schema](docs/architecture/database.md)
- [Core IPC protocol](docs/protocols/core-ipc.md)
- [Claude Code integration (verified CLI behaviour)](docs/architecture/agent-integration.md)
- [Codex integration (app-server, permissions, security boundary)](docs/architecture/codex-integration.md)
- [Agent adapter contract](docs/protocols/agent-adapter-contract.md)
- [Architectural decisions](docs/architecture/decisions.md) and [ADRs](docs/decisions/)

## Status and verification

This is early, milestone-based work. Milestone 1 built the foundation, milestone 2 added native
Claude Code sessions, milestone 3 added workspace isolation, milestone 4 added approval policies,
milestone 5 added native Codex sessions, milestone 6 added task orchestration across agents,
milestone 7 added change integration into the project's branches, and milestone 8 added workflows,
agent teams and mission supervision (ADRs 0033–0056).

What each kind of check covers:

- **Automated tests** (`npm test`): Core, the IPC protocol, storage, the policy engine and
  workspaces, against real Git repositories and deterministic fake Claude and Codex CLIs that speak
  the recorded protocols. The fake CLIs never decide policy; Core does.
- **Real CLI tests** (opt-in, use model quota):
  - sessions, two concurrent workspaces and policy decisions against `claude` 2.1.322 and
    `codex-cli` 0.166.0;
  - a task investigated by Claude, implemented by Codex and reviewed by Claude
    (`tests/real_tasks.rs`, needs both opt-ins);
  - before the pilot (2026-12-07), `real_claude` (`claude` 2.1.337), `real_codex` and
    `real_reports` passed again (a real Claude lead assessing a real Codex analyst's report).
  - Gemini's real test last passed on Gemini CLI 0.70.0.
- **Browser end-to-end tests** (a development harness kept outside the repository): the real React
  UI against a real Core, through a stand-in for the Tauri bridge, with the fake CLIs.
- **Native app** (macOS, bundled `Switchyard.app`): Core auto-launch and reuse, the native IPC
  bridge with reconnection and event replay, protocol-mismatch handling and the native folder
  picker, plus a real Claude Code session driven from the native window (an allowed read, an
  approved and a denied write, a denied shell command, interrupt, stop and resume) and a real Codex
  session (an approved read command, an approved patch, a denied command, interrupt, stop, resume,
  a Core restart) running next to a Claude session. These were manual checks on one macOS machine,
  not an automated suite.

Policies decide what Switchyard answers, approvals are per-request human decisions, and workspaces
separate source trees. None of them is an OS-level sandbox; that is not implemented.

## License

[Functional Source License 1.1, MIT Future License](LICENSE.md) (FSL-1.1-MIT): free to use, change
and share for any purpose except a competing product or service (offering Switchyard, or what it
does, to others as a commercial product). Each version becomes MIT two years after its release.
Versions published before 24 November 2026 remain under the MIT license they were published with.
