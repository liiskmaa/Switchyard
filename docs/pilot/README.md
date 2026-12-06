# Switchyard pilot guide

**Status: prepared, not started.** The pilot starts only when the operator decides; nobody has been
invited.

For the engineers in the first Switchyard pilot (2–3 people, 30 days). It is short on purpose. The
[user guide](../user-guide.md) explains every screen and setting; this page says what is supported in
the pilot, how to start, and what to do when something goes wrong.

**Pilot restrictions. Please read them before anything else:**

- **Intel Macs only.** Apple Silicon (M1 or later) isn't verified yet and is excluded from the
  first cohort.
- **Claude Code and Codex only.** Gemini is experimental and not supported in the pilot.
- **The macOS app is not code-signed.** It is handed to you directly; it is not a public download.
- **No production secrets and no sensitive client data.** Use a repository you are allowed to send
  to Anthropic and OpenAI through your own Claude and Codex accounts.
- **Don't run it on a machine that is under heavy load for long periods** (for example big parallel
  builds or virtual machines all day). Under extreme load, requests can time out.
- **Nothing is pushed.** Switchyard merges approved work into a local branch only; pushing is yours.

---

## 1. System requirements and installation

- **Mac:** an Intel Mac (x86_64) with macOS 11 or later.
  - The pilot build is Intel-only.
  - Apple Silicon Macs (M1 or later, including under Rosetta 2) aren't verified and are excluded
    from the first cohort.
  - Check with Apple menu → About This Mac: the chip or processor must be Intel.
- **Git** and the Xcode Command Line Tools (`xcode-select --install`). Git needs a name and email
  (`git config --global user.name …` / `user.email …`), or delivery refuses to commit.
- **At least one supported agent CLI, installed and logged in** with your own account (see §3):
  - Claude Code: `claude auth login`;
  - Codex: `codex login`.

**Install:**

1. Copy `Switchyard.app` to `/Applications`.
2. **First open:** macOS blocks unsigned apps. Open it once. If you are told it can't be checked:
   - **System Settings → Privacy & Security → Open Anyway**, or
   - in Terminal: `xattr -dr com.apple.quarantine /Applications/Switchyard.app`.
3. **Start it from Terminal** (recommended for the pilot):

   ```sh
   /Applications/Switchyard.app/Contents/MacOS/switchyard-desktop &
   ```

   Why: an app opened from the Dock or Finder gets a minimal `PATH`. Switchyard Core, the background
   process that runs the agents, is started by the app and keeps the environment it was started
   with. Started from Terminal, Core finds `claude`, `codex`, `node`, `npm` and your test tools the
   way your shell does.

   Core keeps running when you close the window. Opening the app from the Dock later reconnects to
   it. After a reboot, start it from Terminal again.

**Where your data lives:**
- **Database:** `~/Library/Application Support/Switchyard`.
- **Workspaces** (one Git worktree per piece of work): the `workspaces` folder there.

To try Switchyard without touching that folder, start it with a separate one:

```sh
SWITCHYARD_DATA_DIR=/tmp/sy-try SWITCHYARD_SOCKET=/tmp/sy-try.sock \
  /Applications/Switchyard.app/Contents/MacOS/switchyard-desktop &
```

## 2. First-run setup

1. **The top bar should say "Core connected".** If it doesn't, see §8.
2. **Agents:** each supported CLI should be listed with its version and "logged in".
   - The version must match §3.
   - If a CLI is missing, it wasn't found. Switchyard looks on your `PATH`, then in `~/.local/bin`
     (plus `~/.claude/local` for Claude), `/opt/homebrew/bin` and `/usr/local/bin`.
   - Or start the app from Terminal with `SWITCHYARD_CLAUDE_BIN=/full/path/to/claude` (or
     `SWITCHYARD_CODEX_BIN`) set. Only a Core started that way picks the setting up, so stop a
     running Core first (**Settings → Stop…**).
3. **Projects → Add repository:** pick a local Git repository with at least one commit (see §4).
4. **Projects → Workflow roles:** which agent investigates, codes and reviews. The defaults are
   fine; press **Save defaults**.
5. **Integrations → Integration settings:** add your test command (program and arguments on
   separate lines, for example `npm` / `test`). Without one, delivery tells you nothing was
   validated.
   - Use a full path (`/opt/homebrew/bin/npm`) if Core wasn't started from Terminal.

## 3. Supported providers

| Provider | Pilot status | Version verified | Notes |
|---|---|---|---|
| Claude Code | **Supported** | 2.1.337 | Not version-locked: Claude Code updates itself, and newer versions usually work but are unverified. Write down `claude --version` when you start, and whenever you report a problem. |
| Codex (`codex-cli`) | **Supported** | 0.166.0 | Other versions are refused. Don't set `SWITCHYARD_ALLOW_UNTESTED_CODEX` during the pilot. Codex's `app-server` mode is marked experimental by OpenAI. |
| Gemini CLI | **Experimental, not supported in the pilot** | 0.70.0 (older); 0.71.1 is refused | Don't enable it. It needs a paid API key and `SWITCHYARD_ALLOW_UNTESTED_GEMINI` for current versions, and isn't verified on them. |

**What "verified" means:**
- the real CLI ran Switchyard's automated session, policy and two-workspace tests;
- a real Claude lead reviewed a real Codex analyst's report.

Full agent teams carrying work all the way to delivery are verified with Switchyard's scripted test
agents, not with real models. Real models may plan poorly; start small.

**Your accounts:**
- Switchyard runs the CLIs with your own logins.
- It never stores your credentials and doesn't call AI services itself.
- Your code and prompts go to Anthropic and OpenAI under your own account terms.

## 4. Safe Git project setup and recommended workflow

- **Use a repository you can afford to experiment on:** a personal project or a clone of a work
  repository (not your only checkout).
- **Remove or ignore** any `.env` and other secret files you don't want an agent to read.
  - Agents read files inside their workspace without asking.
  - Switchyard redacts recognisable secrets from what it stores and shows, but redaction is
    pattern-based and can miss things.
- **Keep your own checkout clean** while delivering: delivery refuses to merge over your
  uncommitted changes, and never overwrites them or ignored files.
- **Recommended loop:**
  - one small, well-described task;
  - let it run;
  - review what is delivered;
  - then a bigger one.
- **Agents never work in your project folder.** Each piece of work runs in its own worktree on a
  `switchyard/<id>` branch. Branches are kept until you delete them yourself.

## 5. Creating and supervising a mission

A *mission* is a task Switchyard carries from description to a merge in your branch.

**Create one:** **Tasks → New task**.
- Give a title, a plain description of what and why, and acceptance criteria (one per line).
- Keep **Run the engineering workflow** ticked, then **Create and start**.

**Two ways to run it:**
- **Fixed workflow** (start here): reasoning → coding (with tests) → Switchyard runs the tests →
  read-only review → delivery. Findings and failed tests go back to reasoning. See the user guide
  §6 B.
- **Agent team:** on a ready task, **Start workflow → Let a supervisor build the team**.
  - A lead agent plans members, subtasks and scopes. Core checks every plan against your limits.
  - Members work one at a time; supervisors check their work against Git.
  - Use it for larger objectives once the fixed workflow works for you. See user guide §6 C.

**Roles:**

| Role | Does | May not |
|---|---|---|
| Lead / supervisor | Plans, delegates, accepts or corrects work, asks you | Change files, approve anything for you |
| Investigation | Reads the code, plans, splits large work | — |
| Implementation | Changes code and writes tests | Leave its scope (Core interrupts it) |
| Review | Checks the change read-only | Change files (blocked), run tests |
| Switchyard Core | Runs the tests, records everything, enforces limits and policies | Push, approve, or merge without you |

**Supervising:**
- **Needs you:** everything that needs you shows at the top of the task page and on **Home**:
  permission requests, questions, proposals.
- **Mission Control** (team panel) shows who works on what and why a member waits or is stuck.
  From there you can **Retry**, **Cancel**, **Reassign** or **Interrupt** a member's work.
  - Switchyard only offers actions Core will allow, and shows Core's answer.
  - Proposals from Switchyard or the lead wait under **Interventions** for your **Approve** or
    **Decline**.
- **Instructions:** **Queue for next turn**, or message the lead. Instructions reach an agent at its
  next turn, never in the middle of one.
- **Delivery:**
  1. **Commit reviewed changes**;
  2. validation runs;
  3. **Approve these commits…** shows the exact commits, diff, review and test results;
  4. approving merges them into your branch.

## 6. Permissions, approvals and security boundaries

**By default:**
- reads inside the workspace run;
- every shell command and file change asks you;
- unknown tools are blocked.

**Policies:**
- **Policies** lets you allow an exact command (`npm test`) or a path ("edits under `docs/`").
- **Auto mode** (per project, off by default) lets file changes and shell commands inside the
  workspace run without asking. Commits, pushes, publishes and deploys still ask.
- Requests you don't answer expire as **denials** (15 minutes by default), never approvals.
- Approving a request never creates a rule. An agent's report never approves, completes or merges
  anything.

**Boundaries. Read these carefully:**
- **Switchyard is not a sandbox.** An approved or auto-allowed command runs as you, with your
  permissions, and can reach files outside the workspace.
  - Approved Codex commands aren't confined by Codex's sandbox.
  - Approve accordingly, and keep auto mode for repositories you trust the agents with.
- **The CLIs keep their own transcripts** (for example `~/.claude/projects`, `~/.codex/sessions`).
  Switchyard doesn't control or redact them.
- **Repository hooks don't run** for Switchyard's commits and merges. Put required checks in the
  validation commands.

## 7. Known limitations

- **One agent step at a time** per task and per team; parallel work needs separate tasks.
- **A turn that never ends waits for you;** there is no automatic timeout.
- **Agents' reports are claims.**
  - A report can be wrong or missing.
  - A very long final message (over about 64 KB) loses its report.
  - "Files changed" per team member is the member's claim; the verified diff is under **Delivery**.
- **No provider fallback:** if an agent's provider hits a usage limit, the step waits for the reset,
  or for you.
- **Very large task descriptions** (hundreds of KB) work but make the task's pages noticeably slower.
- **Team graph:** clicking a node in the team graph does nothing; open a member from the member
  table instead.
- **Activity stream:** the team activity stream shows the newest 2,000 events.
- **Local only:** no pushing, no pull requests, no deployment. macOS only.
- **First start:** the first Core start after installation can take about 10 seconds.

## 8. Troubleshooting and recovery

| Symptom | What to do |
|---|---|
| "Core not connected" | **Settings → Reconnect**, or **Start** if stopped. Only one Core may use a data folder. |
| A CLI is missing under **Agents**, or validation says "not found" | Core was started without your shell's `PATH`. **Settings → Stop…**, quit the app, and start it from Terminal (§1). |
| Codex refused as untested | Install `codex-cli` 0.166.0. |
| Task waits after a restart or crash | Expected: agents never restart on their own. Press **Resume**. |
| A step waits after a usage limit | It continues by itself after the reset. Auth, billing or model errors wait for you: fix the account, then **Resume**. |
| A member keeps failing | In Mission Control, **Retry** (Core allows a few per task), **Reassign** it to another member, or **Cancel** it. |
| A team is off track | **Stop the team**: the code stays in its workspace. Then **Start again with this work**, or **Start again from scratch**. |
| Agent "gave no usable report" | **Send note** asking it to finish with its report, or **Resume**. |
| Delivery stuck at *integrating* after a crash | **Check again**: Core decides from Git. |
| A request was denied you didn't deny | It expired, a rule blocks it, or the session ended. The card and the policy log say which. |

**Everything is recorded:**
- **Activity** has the full journal.
- The Core log is under **Settings**.
- Switchyard never deletes a workspace or branch on its own. To remove one: **Archive**, then
  **Clean up…**, which shows exactly what would be deleted.

## 9. Reporting problems and giving feedback

Send problems and notes to the pilot contact who gave you the app. Please include:

1. what you were doing, what you expected, and what happened;
2. the time it happened, and the task title;
3. `claude --version` and `codex --version`;
4. a screenshot of the screen if useful. Check it shows no secrets or client code you can't share.

**Please don't send:**
- your database;
- the Core log;
- workspace contents;
- agent transcripts.

They can hold code and command output. If more detail is needed, we'll ask for a specific piece and
agree how to share it.

**Each week we'll also ask you for:**
- the numbers from `weekly-metrics.sql` (counts only; see
  [validation plan](validation-plan.md#weekly-numbers));
- a five-minute log (template in the validation plan).
