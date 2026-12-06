# Mission-level supervision ("the conductor"): assessment and plan

Status: **approved with adjustments** (2026-12-05). S2 accepted (ADR 0051). S1 implemented (ADR 0052,
under review). S3 waits for that review; S4–S7 wait for the review of phase 1.

Adjustments from the approval (they override the text below where it differs):

- **Phase 1 is S2 → S1 → S3.** The redaction boundary comes first: no stored command output or
  agent finding is shown in more places before it exists (ADR 0051). ADR numbers move with the
  order: S2 = 0051, S1 = 0052, S3 = 0053 (usage attribution and budgets), S4 = 0054, S5 = 0055, S6 = 0056.
- **One session at a time** (`max_concurrent_sessions` = 1) is a deliberate *current* limitation,
  not a requirement. Separate worktrees per member could allow concurrency later.
- **Stopping a command means interrupting the turn.** Process-tree termination is deferred.
- **S1 does not raise the summary limit.** The lead retrieves complete structured findings
  (evidence, changed files, tests, remaining issues) on demand. Demonstrated by a real read-only
  investigation run.
- **S3 reconciles token use with mission budgets**, including failed lead turns and failed
  executions, and keeps measured, estimated and unavailable usage distinct.
- **Efficiency policy (2026-12-05).** Teams default to the smallest capable team, pass structured
  findings and fetch detail on demand, report in six parts (objective, findings, changes, tests and
  results, remaining problems, next action), and track turns, commands, retries and provider errors
  next to tokens and time. Disproportionate spend and repeated failed approaches are signals. These
  are folded into S1 (report shape), S3 (resource counts and budgets) and S4 (signals), not built
  as separate machinery. Efficiency never lowers tests, security, review or acceptance criteria.
Source: the M8.3 self-development run. In that run the lead could not retrieve the Architecture
Analyst's findings and could not report progress, token use or completion. The user could not
steer the running team.

Legend: ✅ implemented and working · ◐ implemented but incomplete · 🔒 in Core but not reachable by
the lead · 🗣 only through agent self-reporting · ❌ not implemented · ⚠ implemented but not reliably
tested.

## 1. Existing capability assessment

### 1.1 Organization and supervision

| Capability | State | Where | Lead sees it? | Desktop? | Tests |
|---|---|---|---|---|---|
| Pure team decision function, directives, limits | ✅ | `switchyard-tasks/src/organization/{mod,directive}.rs` | n/a | yes | `organization/tests.rs` (≈35 cases) |
| Lead provider selection | ✅ any of Claude, Codex, Gemini (verified resume and permission routing) | `organization.rs:383-427`, `profiles.rs:239-340` | n/a | settings | Codex lead: `tests/organizations.rs`; Claude lead: `team_faults.rs`; **Gemini lead: no test** ⚠ |
| Supervision trigger | ◐ event-driven checkpoints only. There is no periodic review, and only **one session runs at a time** (`max_concurrent_sessions` must be 1, `mod.rs:255`) | `mod.rs:2251-2338` | n/a | — | ✅ |
| Dependencies, waiting, dead dependencies | ✅ Cycles cannot form, because dependencies point only backwards | `mod.rs:1877, 2270, 2408-2511` | yes | board | ✅ |
| Duplicates, loop guard, scope guard | ✅ "Progress" means an `Accept` verdict only | `mod.rs:1715-1971, 2319-2391` | partly | partly | ✅ |
| Goal check, diagnostician, watchdog | ✅ one open step per team, not per member | ADR 0045, 0046, 0050 | Nudge/Advise only | cards | ✅ (no silent-agent integration test ⚠) |
| Priorities | ❌ no concept | — | — | — | — |

### 1.2 Reports and findings

| Capability | State | Where |
|---|---|---|
| Report parsing and persistence | ✅ full report in `messages.payload.report`, `findings`/`proposals` rows, assignment `reported` + outcome. Survives restart. | `reactor.rs::apply_report` |
| Unusable or missing report | ✅ recorded (`malformed_report`: error, excerpt, truncation) | `reactor.rs::record_unusable_turn` |
| Turn failed before reporting | ✅ `TurnFailed{reason, setback}` | `reactor.rs:225-243`, ADR 0049 |
| **What reaches the lead** | 🔒 **`report.summary` only** (≤2000 chars), plus `details` for a challenge. Findings, details, changed files, acceptance and tests never reach the prompt. An investigation changes no files, so its Git evidence is empty. | `organization.rs:1221`, `render.rs:88-103` |
| Report state per subtask | ◐ assignment outcome strings, re-derived everywhere | — |
| Intermediate progress reports | ❌ only a final report per turn | — |
| Context window for the lead | ◐ newest 60 entries; older ones drop silently | `render.rs:290-301` |

### 1.3 Commands, tools and processes

| Capability | State | Where |
|---|---|---|
| Tool start and end events, linked by `tool_use_id` (+ causation) | ✅ | `envelope.rs:53-69`, `agents/supervisor.rs:100-130` |
| Tool name and arguments | ◐ Claude: raw input. Codex: `{command, cwd}`. **Gemini: title/kind only (`rawInput` ignored)** | per adapter |
| Duration | ◐ only by subtracting envelope times. Codex's `durationMs` is ignored | `codex/protocol.rs:822-834` |
| Exit status | ◐ Codex: prefixed **as text** to the output. Claude/Gemini: none | same |
| stdout/stderr | ◐ one string, first 8 KiB (the *tail* is lost, which is where errors usually are). Claude's structured `tool_use_result` and Codex's `outputDelta` are not read | `event.rs:9-16` |
| Running commands | 🔒 only as "a start without an end yet" | — |
| **Redaction of persisted tool input and output** | ❌ **none**. Commands and output go into the append-only journal verbatim | — |
| Agent PID | ✅ `sessions.pid`, shown in desktop | `sessions.rs:19` |
| Commands the agent runs (its child processes) | ❌ not tracked. `terminate` signals the agent's own PID (`kill`, not `killpg`) | `process.rs:146-170` |
| Stop one command | ❌ only the whole turn can be interrupted (Claude interrupt, Codex `turn/interrupt`, ACP `session/cancel`) | `sessions.interrupt` |
| Activity time | ◐ `last_activity_at` = last journaled event. A long test run looks silent, and a busy loop looks active | `watchdog.rs:216-239` |
| What the lead sees of a running member | ❌ nothing: no elapsed time, tokens or commands. A failure count only after 3 failed tools | `render.rs:106-330`, `organization.rs:1152-1189` |

### 1.4 Tokens

| Capability | State |
|---|---|
| Per turn (input / cached / output / reasoning / total, cost) | ✅ in the journal (`agent.turn_completed.usage`), provider-reported |
| Per task (tree + supervisors + side sessions), `turns_without_tokens` | ✅ `tasks/usage.rs` → `TaskDetail.usage` |
| Per member, per subtask | ❌ |
| Team total | ◐ `OrgState.tokens` (limit source) **misses failed supervision turns** |
| Measured vs unavailable | ◐ only as a count of turns without tokens |
| Visible to the lead | ❌ |

### 1.5 Desktop

| View | State |
|---|---|
| Team panel (flow, live activity, goal, board, collapsed plan/findings/limits) | ✅ member state derived in TS (`team.ts`): idle/working/checking/done. **No failed, blocked or waiting-approval member state** |
| Team tokens | ◐ only inside the collapsed "Limits" section |
| "Message the lead" | ◐ **only while the team waits** |
| Session timeline (per agent: tool input/output) | ✅ no durations, no exit codes |
| Global activity | ◐ last 200 events, one filter (event type), outdated empty text |

## 2. Confirmed gaps (with references)

- **G1. Findings never reach the lead.** `organization.rs:1221` reads only `report["summary"]`, and
  `render.rs:90` prints it. The cause of the "lost analyst" observation.
- **G2. No explicit report state.** "Working, reported, unusable, failed before reporting, ended
  without one" exist only as outcome strings.
- **G3. Command records are lossy and provider-uneven.** There are no typed exit code, duration,
  cwd or stderr fields. Output keeps the head and loses the tail. Gemini drops its arguments. Codex
  drops `durationMs`.
- **G4. Persisted tool output is not redacted.** This is an existing exposure risk, independent of
  this mission, and it gets worse once the output is shown more widely.
- **G5. No per-member status in Core.** No member can be failed, waiting on approval, waiting on a
  provider, waiting on a dependency or showing no progress.
- **G6. No progress signals beyond "last event".** There is no repetition detection, no
  "N commands without a finding", and no cost-against-progress comparison.
- **G7. The lead is blind between checkpoints**, and can't run while a member works (one session
  at a time).
- **G8. Tokens are not broken down per member or per subtask**, and the team total is inconsistent
  with the journal.
- **G9. Interventions are missing.** There is no status request, no question to a specific member,
  no cancel or reassign from the team page, no message to the lead while the team runs, no
  priority, and no per-command stop.
- **G10. Gemini as lead is untested.**

## 3. Proposed architecture

**Principle: Core observes continuously and deterministically. The lead judges at checkpoints.**
Because a team runs one session at a time, an LLM lead cannot watch a member mid-turn.
Lifting that limit would be a much larger change that weakens existing guarantees (shared
workspace, one writer). Instead:

1. **Command ledger (Core, telemetry).** The adapters emit a provider-neutral `ToolCall` record
   with typed fields: `call_id, tool, kind (shell|read|edit|search|other), args (redacted,
   bounded), cwd, started_ms, ended_ms, duration_ms, exit_code?, outcome, output_head + output_tail
   (redacted, bounded), *_truncated`, and a capability flag per field
   (`measured | not_exposed_by_provider`). It is journaled as today's tool events with extra
   fields, so this is additive and gets no new table. A per-session projection
   (`commands.list{session}`) is computed from the journal, bounded and paged. Redaction is one
   pure function (`switchyard-agents::redact`) applied **before** journaling: known secret shapes,
   `KEY=value` with secret-like keys, and values of the env vars Switchyard passed to the process.
   Old events are not rewritten (the journal is append-only); the UI marks them "recorded before
   redaction".
2. **Progress signals (pure, `switchyard-tasks::progress`).** These are computed from the ledger
   and the journal, never from agent claims:
   - last activity, last meaningful progress (a file change, a new finding, a report, a test that
     passed or newly failed, a new command that was not a repeat), running command and its age;
   - repetition: the same normalized command or tool call N times without new output, or the same
     failing command again;
   - effort without result: tokens and commands since the last meaningful progress.

   A running command whose kind is build or test, or which exceeds no threshold, is never "stuck".
   Thresholds live in `Limits` (per-project settings). Every classification carries its evidence:
   the commands, times and counts.
3. **Member status (pure, `organization::status`).** One `MemberStatus` per agent: `working |
   running_command{cmd, since} | waiting_approval | waiting_user | waiting_on{tasks} |
   waiting_provider{until} | no_progress{evidence} | repeating{evidence} | report_pending |
   failed{reason} | done | idle`, plus `ReportState` and the usage breakdown. The watchdog, the lead's
   prompt and the desktop all read this **same** projection.
4. **Reports reach the lead (ADR 0051).** `WorkerOutcome` carries a `ReportDigest` (summary,
   details, findings, changed files, tests run and results, remaining work, risks), built from
   Core's stored report. The lead's prompt renders digests under a byte budget and states what it
   left out. An optional *progress* report kind (intermediate, non-final) uses the same block
   format with `"kind": "progress"`, so an agent can publish findings before it finishes. It
   never ends the assignment. This bumps `CONTEXT_VERSION`, and the fakes are updated with it.
5. **The lead sees the orchestra.** Every supervision prompt gets a "Team status" section rendered
   from (3): each member's state, elapsed time, tokens (measured/partial/unavailable),
   running/last command, and progress evidence. Severe signals (repeating, no progress past the
   threshold) become an `Observed` checkpoint. That **interrupts the member's turn**, using the
   existing ADR 0036 observation path, so the lead decides. That is the only way to "conduct" with
   one session at a time, and it already exists for scope violations.
6. **Interventions (ADR 0052)** are new `organization::Input` variants through the existing
   driver. Each is journaled as `organization.intervened` (who, what, why):
   - `RequestStatus` (lead's next turn answers with a status entry);
   - `AskMember{task, question}` (a clarification turn on that member's task, under the normal
     limits and policies);
   - `CancelSubtask` and `Reassign{task, to}` (the same transitions as the lead's verdicts);
   - `SetPriority{task, rank}` (orders runnable work, never overrides dependencies);
   - `Instruct` while running (it exists; the UI exposes it always).

   The lead's directive gains the same `priority` and `ask` verbs. The lead does not gain
   "terminate a command": a per-command stop is **interrupt the turn** (verified on all three
   providers) and the lead is told why. A real per-command kill needs child-process tracking that
   doesn't exist; it is deferred (see risks).
7. **Tokens.** A per-session sum from the journal, grouped by member and subtask, each tagged
   `measured | partial(n turns without usage) | unavailable`. Session sets are disjoint, so nothing
   is double-counted. `OrgState.tokens` also counts failed supervision turns.
8. **Mission Control** is the existing team page, reorganized, not a new dashboard:
   - needs-you on top;
   - a mission strip (objective, state, done/total subtasks, never a percentage, elapsed time,
     tokens);
   - a member table (status + reason, current subtask, running command + age, last progress,
     tokens, actions);
   - an agent drawer (report and findings, command ledger with durations, exit codes and output,
     timeline, files changed);
   - a team activity stream filterable by member, subtask, kind and severity;
   - destructive actions (cancel, reassign, interrupt) confirm first.

Protocol: additive fields on `organizations.get` plus new methods `organizations.intervene`,
`commands.list`, and `organizations.activity` (paged). These are added to `ALLOWED_METHODS` and
`protocol.ts`. `PROTOCOL_VERSION` 4 → 5 is needed only if a field's meaning changes; the plan
avoids that.

## 4. Prioritised plan (vertical slices)

Order follows the brief (foundation → intelligence → control → UI). Each slice ships its Core
part, the lead's view of it, a thin UI and tests together. That way no slice is "telemetry nobody
sees". The order is changed in one place: **S1 (reports to the lead)** goes first, because it is
the confirmed failure from the real run and depends on nothing.

| # | Slice | Gaps | ADR |
|---|---|---|---|
| S1 | Reports reach the lead: `ReportDigest`, `ReportState`, budgeted rendering, report files (**done**, under review; progress reports deferred) | G1, G2 | [0052](../decisions/0052-member-reports-for-supervisors.md) |
| S2 | Command ledger + redaction, all three adapters + fakes (**done**, under review) | G3, G4 | [0051](../decisions/0051-redaction-and-command-ledger.md) |
| S3 | Token breakdown per member and subtask, measured/unavailable, team total fix | G8 | 0053 |
| S4 | Progress signals + member status projection; watchdog reads it; lead's "Team status" section (**done**, under review; the interrupting checkpoint for a severe signal moved to S5 as an intervention) | G5, G6, G7 | [0054](../decisions/0054-supervisory-intelligence.md) |
| S5 | Interventions: interrupt the running turn (automatic only for a repeating failing command; proposed for a stall or a long command), retry (lead proposes, user approves), the user's cancel and reassign; each journaled with its status (**done**, under review; status request, ask member and priority deferred) | G9 | [0055](../decisions/0055-supervised-intervention.md) |
| S6 | Mission Control UI: mission strip, member table, agent drawer, team activity stream (**done**, under review; the activity stream uses `events.list`, `organizations.activity` deferred) | — | [0056](../decisions/0056-mission-control.md) |
| S7 | Gemini lead coverage + final real multi-agent acceptance mission | G10 | — |

## 5. Acceptance criteria (per slice; each verified by an executed test)

- **S1:**
  - an analyst's findings, with their paths, appear in the lead's next prompt;
  - they still do after a Core restart between the report and the supervision turn;
  - "no report", "still working", "unusable report", "failed before reporting" and "progress
    report only" render differently, both to the lead and through `organizations.get`;
  - a report over the budget is cut with an explicit "N findings omitted: see subtask X" line.
- **S2:**
  - for each fake provider, a command's start, end, duration, exit code and output head and tail
    are recorded, with `not_exposed_by_provider` where the CLI gives nothing;
  - a secret in a command or its output (passed env value, `TOKEN=…`, known key shapes) never
    reaches the journal;
  - output keeps its tail;
  - two concurrent sessions' ledgers don't mix.
- **S3:**
  - the sum of members = the task total = the journal sum;
  - a reassigned subtask's turns are counted once;
  - a provider without usage shows "unavailable", not 0;
  - the team limit includes failed supervision turns.
- **S4:**
  - a member running a 20-minute test command is `running_command`, not stalled;
  - one repeating the same failing command N times is `repeating`, with those commands as
    evidence, and the lead gets a checkpoint;
  - a member waiting on an approval, a dependency or a provider reset is never stalled;
  - a failed member is never shown as active;
  - all of this holds after a restart (the projection is rebuilt from the journal).
- **S5:**
  - each intervention is journaled;
  - each survives a restart mid-way;
  - a cancel leaves no active assignment;
  - a reassign keeps the old history;
  - pause → resume restores the same state;
  - no intervention bypasses the policy (a test asserts that an approval still asks).
- **S6:**
  - vitest for the status, ledger and filter derivations;
  - the real app driven over fakes shows each member state;
  - the screenshots are checked by a person.
- **S7:**
  - the team suite passes with a Gemini lead (fake);
  - one real multi-agent mission on this repo, after which the user can answer the eight
    definition-of-done questions from the app alone.

Each slice's report lists: scope, the exact commands
(`cargo test -p switchyard-core --test organizations`, `--test team_faults -- --test-threads=4`,
the new `--test commands`, `npm run lint`, `npm test`), the actual results, and known limitations.

## 6. Risks and migration

- **Prompt growth (S1, S4)** raises lead cost. Mitigation: fixed byte budgets with explicit
  omissions, and digests over raw output.
- **Redaction is best-effort.** A pattern-based redactor can miss novel secrets. Do not describe it
  as a guarantee (as with policies). Old journal rows stay unredacted, because the journal is
  append-only and is not rewritten. Wiping them would need a separate, user-confirmed decision.
- **Journal growth.** The ledger adds fields to existing events, not new events. Head and tail
  output is capped at 4 + 4 KiB. There is no retention today, so retention is out of scope here
  but noted.
- **False stall signals.** Thresholds are configurable. Build and test commands are classified by
  the known test-command list (engineering@2 test gate). A signal only interrupts and asks the
  lead; it never cancels.
- **Per-command kill.** Not offered in this mission. Killing a child process the CLI started needs
  process-tree tracking (no `killpg` of the agent's group, which would take the CLI with it), and
  the CLIs would see an unexplained failure. Turn interrupt is the safe, verified equivalent.
- **Old team states.** All new `OrgState` fields are `#[serde(default)]`. Teams started before keep
  their routing (the engineering@2 rule). New checkpoints apply only to teams whose state carries
  the flag set at start.
- **Codex as lead** reads files through shell (`file_read_tool: Unsupported`), so its evidence
  checks may hit approvals. S1 reduces this by putting the evidence in the prompt.
- **Scope.** S1–S5 are Core-heavy (≈4 ADRs). S6 depends on S2–S5's fields. Recommended first
  approval: S1 + S2 + S3 (the foundation), then review before S4.
