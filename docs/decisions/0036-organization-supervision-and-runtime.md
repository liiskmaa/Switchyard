# ADR 0036: Supervision and execution in an organization

- Status: accepted (2026-11-15)

## Context

Supervisors must not disappear after delegating, but calling a model on every event is wasteful and
the existing runtime has firm limits: one live session per workspace (ADR 0012/0013), one task's open
assignments per workspace, resumable sessions, interruptible turns, messages queued for the next turn.
Neither CLI's mid-turn steering is verified (Claude: unsupported; Codex: `turn/steer` unverified).

## Decision

1. **One session at a time per organization.** An organization works in one workspace (a Core-owned
   worktree). Core alternates: a work turn (an M6 assignment of the specialist), then a supervision turn
   (the supervisor's own read-only session, resumed so it keeps its conversation), then the next step.
   The limit `max_concurrent_sessions` exists and must be 1. Hierarchy does not imply parallelism;
   parallel work needs one workspace per branch of the tree and merging, a later milestone.
2. **Event-driven checkpoints.** A supervisor is called when something in its scope needs it: a plan,
   reported work (with verified evidence), an observation, an escalation, an answer, a rejected
   directive, or "every subtask finished". Checkpoints for the same supervisor and scope are merged.
3. **Continuous observation without a model.** During a work turn Core watches the journal: a file
   change (Claude `Write`/`Edit`/`NotebookEdit`, Codex `apply_patch`, from `agent.tool_started` or
   `agent.permission_requested`) outside the task's scope, or three failed tool operations, is an
   observation. Core records it as verified context and **interrupts the turn at once** (the
   assignment is cancelled and its session stopped; a pending approval is denied by the stop). The
   supervisor decides at its checkpoint. A permission request is never answered by this path: the
   M4 evaluation is unchanged.
4. **Instructions reach the next turn.** A correction or reassignment is delivered as
   `organization.instructions` in the next work turn's task context (context v2), which continues the
   specialist's conversation when the CLI can resume it. `organization.work_started` records exactly
   which instructions were sent. Switchyard never claims to steer a running turn.
5. **Questions and unusable turns end the turn.** A specialist's question or a turn without a usable
   report becomes a checkpoint (one automatic retry first for unusable turns) and its assignment is
   ended, so the workspace is free for the supervisor.
6. **Restarts.** A turn running when Core stops did not survive: at startup the organization waits for
   the user, before the journal replay, so a replayed end of that turn changes nothing. Agents are never
   restarted automatically (as in M8.1).
7. **Bounded.** Directive repairs (2), corrections per task, retries, supervision turns, minutes,
   cost/tokens where reported; reaching one makes the organization wait with the reason. Duplicate task
   titles under one coordination task, unknown or out-of-scope owners, circular or missing
   dependencies and agents beyond the depth are rejected.

## Consequences

- The user sees what runs now, who decided what and why, and every intervention, in the journal and the
  shared context.
- Throughput is sequential; supervision adds a model turn per checkpoint. Both are stated in the UI.
- Fakes cannot show real model collaboration; tests prove the machinery with scripted directives.

## Addendum: what counts as a failed tool operation (2026-12-05)

Real-CLI runs of the ADR 0052 investigation demo showed a member interrupted before it could
report. Every `agent.tool_failed` that was not a rejection counted toward the three-failure
observation. That included commands that ran and exited non-zero: a failing test, a check script
that exits 3, a probe for a missing directory. In an investigation those results are the evidence.

- **Rule.** A failed tool operation counts only when it has no exit code
  (`organization::counts_as_tool_failure`). A command that ran carries its exit code and never
  counts. These still count, unchanged:
  - a tool error result (a Read of a missing file);
  - a command that did not run, or timed out;
  - a failed patch;
  - any provider failure without an exit code.

  Rejected operations never counted. The threshold (three) and the interruption are unchanged.
- **Claude.** A Bash command that exits non-zero comes back as an error result whose first line is
  `Exit code N`; this was verified against 2.1.337. The adapter now sets `exit_code` from that line,
  only for Bash. A zero exit is still not reported, so the ledger names `exit_code_on_success` as
  not exposed (ADR 0051's table).
- **Codex** already reported `exitCode`.
- **Gemini** (ACP) reports no exit code, so a Gemini command that exits non-zero still counts. This
  is a known limit until its CLI exposes the code.
- Exit codes and output stay in the command ledger as evidence for the supervisor (ADR 0052).

Assessed and deferred: a report-only turn after an interruption, so a member could still report
with no tools. The adapters cannot do this without new architecture:

- Claude's tools are fixed when the process launches (`--tools`), so it would need a relaunch on
  resume.
- Codex has no per-turn switch that turns tools off; every request would have to be denied by a new
  policy path.
- ACP offers neither.

Each adapter would need a new launch mode, and the organization a new step. Until then, an
interrupted member's last message reaches the supervisor as an unstructured claim (ADR 0052
addendum), and the supervisor decides.

Tests (`--test organizations`):

- `commands_that_exit_non_zero_do_not_consume_the_failure_allowance` (Codex: exit 1, a diagnostic
  that exits 3, two missing-file probes; reported, nothing observed);
- `only_genuine_tool_failures_count_in_a_mixed_sequence` (Claude: three non-zero exits and two Read
  errors report; a third Read error interrupts);
- `three_genuine_tool_failures_still_interrupt_the_turn`.

Also `claude::wire` `a_bash_command_that_exits_non_zero_has_its_exit_code` (a timeout and a Read
error have none) and `--test commands`, where Claude's failing command now has its exit code.
