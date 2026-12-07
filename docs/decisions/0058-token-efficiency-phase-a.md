# ADR 0058: Token efficiency phase A: pause stops, usage categories, dependency hand-off, investigation contract

- Status: accepted for review (2026-12-07), corrected after its acceptance review (2026-12-07: every
  registered session halted, the delivery race, pausing versus paused, the aggregate hand-off bound,
  the enforcement boundary of investigations, triage). Token efficiency phase A (A1–A4). Builds on ADR 0053 (usage
  attribution), ADR 0057 (default budgets), ADR 0052 (members' reports) and ADR 0037/0042 (auto mode).

## Context

The self-development team's mission used 15.56M tokens ($19.54 estimated). The P0 investigation measured
four causes this ADR addresses:
- 4.30M tokens (28%) were spent **after the user pressed Pause**. Pause let the running turn finish, and
  one `implement` turn ran 23 more requests.
- The Claude adapter folded **cache writes** (priced about twice fresh input) into `input_tokens`, so the
  "uncached input" the user and the lead saw was really cache writes. Nobody could see request counts
  or context size, which actually drive the cost.
- A dependency handed on only a **2,000-character summary**, so `plan-doc` re-opened 70% of the files
  `diagnose` had already read.
- **Investigations ran test suites and builds**: 1–8% of tokens, but also wall-clock time and background
  processes, without anyone deciding they were needed.

## Decision

### A1. Pause means stop

`workflows.pause` on a team (`TaskService::pause_team`):
1. Commits `Input::Pause`. The team is `paused` from `running`, or from `waiting` when no question is
   pending. A timed wait (`resume_at_ms`) is cleared.
2. Closes the team's **gate** (`tasks/gate.rs`, in memory). Every place that starts a team session
   registers it with the gate after it starts and before its prompt is sent:
   - a supervision turn (`run_supervision`);
   - a member's assignment (`start_assignment`, for `org:` step keys);
   - a goal check or diagnosis side session (`side_turn`).

   Closing the gate takes a snapshot of the registered sessions in the same critical section. A session
   is therefore either in the snapshot, or refused, in which case its starter stops it and sends nothing.
   The snapshot is kept in the gate's halting set, whoever closed the gate (committing the pause closes
   it in `perform_org`, before `pause_team` reads it): `pause_team` halts every session in that set.
   The acceptance review found the first version discarded that snapshot, so a running goal check or
   diagnosis was never halted; `pause_halts_a_running_goal_check` and `pause_halts_a_running_diagnosis`
   cover it.
3. **Halts** every session in the halting set and every session Core's records name (supervisors, open
   assignments) with `AgentService::halt` (idempotent: halting twice changes nothing):
   - Core sends that session nothing more: `send` refuses while it is stopping;
   - its pending approvals are cancelled and denied to the agent;
   - every permission request it makes from then on is denied **without evaluation**, and an
     `agent.warning` is journaled ("Denied X without evaluation: the session is being stopped");
   - a request evaluated just before the halt cannot slip through: every decision is queued to the
     adapter by `deliver_decision`, which reserves the adapter's queue place first (the only wait),
     then chooses and queues the decision under the same `attached` lock `halt` takes to mark the
     session stopping. An `allow` is either queued before the session was marked stopping (ahead of
     the interrupt and stop that follow, so it was delivered before the pause, not after), or it is
     replaced by a deny and journaled as withheld. A pending approval committed after the halt's
     cancellation is cancelled by the request path itself. Test hook: `permission_delivery_test_pause`;
     test `an_allow_evaluated_before_a_pause_is_not_delivered_after_it`.
4. Acknowledges. In the background, a running member's assignment is cancelled with the outcome
   `paused by the user`. Every halted session is stopped (interrupted, then killed after a 3-second
   grace period). A supervision turn the stop cut short is settled as interrupted.

Interrupted work never runs again by itself:
- A member's cancelled turn comes back as `WorkerOutcome::Interrupted`, because Pause sets
  `interrupting`. Its task becomes `reported`, and its supervisor gets a checkpoint saying why.
- While paused, `Input::Interrupted` keeps the team **paused** (it used to turn it into `waiting`):
  - a supervision checkpoint is queued again;
  - a member's turn (after a restart) goes to the lead.
- **Resume** asks the lead, which decides.
- At startup Core closes the gate of every team stored as paused, so **a restart keeps the pause**.
- The diagnostician's automatic remedy is `Input::ResumeWaiting`. It resumes only a waiting team,
  never a paused one: a pause the user makes while a diagnosis runs outranks the diagnosis.

**The guarantee, exactly.** Once Core has acknowledged Pause:
- Core sends no further message to any session of the team, so no new agent turn starts.
- Core starts no new session for the team.
- Core allows no further permission-gated tool use.

What it does not guarantee:
- The model request already in flight completes or is aborted by the interrupt.
- A tool the CLI runs without asking Switchyard can still run until the interrupt or kill lands. For
  Codex, those are the commands it treats as known-safe and read-only under `untrusted`.
- A message whose delivery had already begun when Pause arrived may reach the agent.
- Processes are gone within about 3 s plus the stop's grace periods. Requesting an interrupt is not
  taken as the process having stopped.

**Pausing versus paused.** The stored status is `paused` from the acknowledgement (the gate is closed
throughout), but while any session the pause halted still has a process, `organizations.get`,
`workflows.get` and `tasks.get` report the status **`pausing`** (`OrganizationInfo.interrupting`
counts those sessions), every view of the app shows *Pausing*, and `workflows.resume` refuses. When
the last one has exited, `organization.pause_completed {stopped}` is journaled once and the status is
`paused`. A restart while pausing leaves the team `paused`: Core's shutdown stopped the processes, and
startup closes the gate again (no `pause_completed` is journaled for that pause). Test:
`a_pause_is_pausing_until_its_processes_exit_and_survives_a_restart`.

Usage of interrupted turns is never a fake zero. An aborted Claude turn reports no final usage, but its
requests were observed (A2): its input side is counted as a **partial** turn, a lower bound.

Out of scope:
- Fixed `engineering@` workflows keep their pause, which lets the current step finish.
- The task supervisor (ADR 0041) is started by the user and is not part of a team, so a team's pause
  does not stop it.

### A2. Usage categories

Additive, optional fields. Old journal records load unchanged, and their new categories show as
unavailable, never 0.
- `TokenUsage` (on `agent.turn_completed.usage`):
  - `cache_write_tokens` (Claude `cacheCreationInputTokens`, Codex `cacheWriteInputTokens`, Gemini
    `cachedWriteTokens` when present);
  - `reasoning_tokens` (Claude `thinkingTokens`, Codex `reasoningOutputTokens`, Gemini `thoughtTokens`).

  Reasoning is reported inside output and never added to `total_tokens`.
- `agent.turn_completed.requests`: `{requests, max_context_tokens, input_tokens, cached_input_tokens,
  cache_write_tokens?}` per turn:
  - Claude: per assistant message id; the input side sums exactly to the CLI's `modelUsage` in the
    recorded fixtures;
  - Codex: per `thread/tokenUsage/updated`;
  - Gemini: absent, because it reports usage only at the end.
- `Totals` gains:
  - `cache_write_tokens`, `reasoning_tokens`, `requests` and `max_context_tokens`, each `None` when no
    turn reported it, with `turns_without_*` counts;
  - `turns_partial`.

  `uncached_input_tokens()` is input minus cache reads minus cache writes.

Labels:
- The lead's budget section and the team page say "uncached input" only when every turn reported its
  cache writes. Otherwise they say "other input (may include cache writes)".
- The team page adds a cache-writes column, the request count, the largest context and reasoning.

### A3. Structured dependency hand-off (context v10)

Each `dependencies[]` entry carries:
- `assignment_id`;
- `report`: the dependency's latest structured report as Core recorded it, redacted;
- `files_read`: the files its session opened, from the journal, as `path:FROM-TO` when a line range
  was read (up to 400 per dependency from the journal; more are counted);
- `report_file`: the team's `.switchyard/report-<key>.md`, when it exists;
- `report_shortened`, `omitted` (entries left out per list, e.g. `files_read`, `report.findings`) and
  `omitted_fields` (report fields left out); the context's `dependencies_omitted` counts dependencies
  left out entirely.

`result_summary` is dropped when `report` is present, so nothing is given twice. A non-object report
is not handed on. Only real dependencies (`dependencies_of`) are included, for team and non-team tasks
alike.

**The bound is on the whole hand-off: 32 KiB** (`switchyard_tasks::handoff::MAX_HANDOFF_BYTES`),
measured as the prompt carries it: the pretty-printed `dependencies` (and `dependencies_omitted`)
fields at their depth in the context, plus the note. (The first version bounded each report to 12,000
bytes of compact JSON, with no total: about 176 KB at a team's default limits.) `handoff::bound`:
- keeps, per dependency and in this order: identity and status; the report's type and summary;
  blockers and open questions; findings and evidence; files read; the other report fields; the texts
  in full instead of shortened (summary 2,000, list items 500, other fields 1,000 characters);
- shares the budget by water-filling: dependencies needing little get all of it, the others an equal
  share of the rest, so an early dependency cannot take the budget from later ones;
- never shortens a path or anchor: `files_read` entries and `path`/`file`/`line` fields are kept
  whole or left out and counted; a list keeps its longest prefix that fits;
- when not even every identity fits (many non-team dependencies), keeps the leading ones and counts
  the rest; it is deterministic, and the 4 MiB prompt limit is unchanged.

The aggregate bound and its cut markers changed the context format, so the context version is 10. The
first version of this hand-off (v9, each report bounded on its own) was never released: no stored v9
context needs a migration, and a v9 context still loads (every new field has a default).

The prompt labels the report a claim and `files_read` a fact, explains the cut markers and points to
`report_file` for what was cut. It tells the agent to build on the evidence and to re-read only for a
missing detail or a specific doubt, naming which. Contexts without a hand-off get no new text.

### A4. The investigation contract

What is enforced and what is only asked of the agent, exactly:

| An investigation (auto mode on) | How it is handled |
|---|---|
| Changes files (Edit/Write, or shell such as `sed -i`) | **Instruction to the model only.** An investigation session has write access; auto mode allows its in-workspace file changes and shell. Path, `.git` and unknown-field restrictions still apply. |
| Polls with repeated foreground commands | **Instruction only.** The watchdog reports repeating or long commands; only a repeating *failing* command is interrupted (ADR 0055). |
| Runs a test, build, type-check, lint or install command `validation_action` recognises | **Requires operator approval** (`investigation_validation`). |
| Starts a background command | **Requires operator approval** (`investigation_background`). |
| Runs an expensive command not recognised (a script that runs a suite, `docker build`) | **Not covered**: allowed. |
| Runs a command an exact-command allow rule names | Allowed for that exact line: the operator's rule is the explicit authorization. |

With auto mode off, file changes and shell ask as before (the default `ask`), for every role.

- **Policy** (pure). `RequestScope.investigation` is set by Core from the session's active assignment
  role. In auto mode, with no exact-command rule deciding:
  - a test, build, type-check, lint or install command of an investigation (`validation_action`, a
    broad text scan like `release_action`) asks (`investigation_validation`);
  - so does a background command (`investigation_background`).

  The operator's approval, or an exact-command rule, is the explicit authorization. Other roles,
  Core's test gate, and auto mode off are unchanged.
- **Prompt.** The investigate role (not triage) gets the contract:
  - establish facts by reading;
  - change no file;
  - no suites, builds or installs unless asked (Switchyard runs the implementer's tests itself);
  - no polling;
  - stop when the questions are answered or what is left needs a run, a change or a decision;
  - read large files in parts;
  - state in `details` what was inspected, established and uncertain, and why the investigation is
    complete.

  Its example report runs no tests. The prompt says which parts Switchyard enforces and that file
  changes are not blocked.
- **Triage** (ADR 0038) runs as an investigation step (`investigate#N`, `Role::Investigate`), so the
  policy treats it as an investigation. Its prompt now states the same contract and approval rule, in
  place of the plain investigation's findings instructions (test
  `triage_runs_as_an_investigation_and_its_prompt_says_so`); the policy is unchanged.

## Consequences

- A paused team costs nothing more after the acknowledgement, apart from the in-flight request
  described above.
- Usage shows what drives cost (cache writes, requests, context) with honest gaps.
- Dependent work starts from the evidence, and the whole hand-off takes at most 32 KiB of a prompt.
  The ≤30% re-opened-files target is **not measured** here: that needs a real-model run.
- Investigations ask before validating in auto mode: one more question when a run is really needed.
- Tests:
  - pure: organization pause, interruption and `ResumeWaiting`; usage categories and partial turns;
    `handoff::bound` and the v10 notes; `validation_action`; policy evaluation;
  - fixture: Claude per-request sums against `modelUsage`; Codex request counts and reasoning;
  - Core (`tests/organizations.rs`): a member and the lead interrupted on Pause, a denied request
    after the acknowledgement, a restart keeping the pause, a waiting team paused, the plan-doc
    hand-off, an investigation's `cargo test` asking and then running once approved;
  - UI: paused versus pausing, and cache-write wording.
