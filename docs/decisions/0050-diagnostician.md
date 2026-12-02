# ADR 0050: The diagnostician

- Status: accepted (2026-12-02), stage 1 (diagnosis, safe remedies, bug reports)

## Context

In real use, teams and workflows stopped with reasons the user could not act on: a directive
"larger than 6144 bytes", a report "not recorded because the message was too long", a task
"worked on 3 times" because a misplaced field threw away the report. Each needed someone to read
the journal, the state and the agents' last words to find the cause. Switchyard has all of that
in its own records and has agents that can read it.

## Decision

1. **When.** The watchdog loop (ADR 0045) diagnoses a workflow or team that has **waited for
   the user** for `Limits::diagnose_after_ms` (default 2 min). It does not diagnose waits whose
   way on is already clear: an open question, the delivery stage (its own panel), a wait that ends
   by itself (a provider's reset, ADR 0049), or a spent cost/token limit. Each distinct wait (its
   reason without counts, `diagnosis::signature`) is diagnosed **once**; at most 6 diagnoses per
   task. A diagnosis that gave no answer is not retried for the same wait. It never runs at the
   same time as the goal check (one side session).
2. **Who.** A fresh read-only session in the task's side workspace, on another provider than the
   one at work (the lead's, or the last step's) when one is installed (`TaskService::referee`,
   shared with the goal check, `side_turn`).
3. **The case file** comes from Core's records only (`diagnose.rs::gather`): the wait reason and
   what Resume would do; the workflow's state, or the team's limits, use, agents and tasks; the last
   80 journal events of the task and the team's subtasks; the last words and failures of the three
   most recent agent sessions (claims); the Git changes; and a primer on how Switchyard works.
4. **The answer** is a `switchyard-diagnosis` block: cause (`provider`, `agent`, `task`,
   `environment`, `switchyard`, `unknown`), summary, evidence, one remedy (`resume`,
   `message_lead`, `ask_user`, `stop`, `none`), a message, and for `switchyard` a bug report
   (observed, expected, reproduce). The parser is lenient about form: a usable diagnosis is not
   thrown away over a format detail (a workflow's `message_lead` becomes `ask_user`).
5. **Safe remedies only** (`diagnosis::automatic`), and only if the wait is still the same when
   the answer arrives: `resume` resumes as the user's Resume would (at most 2 per task);
   `message_lead` hands the diagnosis to the team's lead (`organization::Input::Advise`), recorded
   as a **claim** by `diagnostician`, never as verified context. `ask_user`, `stop` and `none` are
   shown to the user; nothing else happens.
6. **Journal and UI.** `task.diagnosed {signature, diagnosis, by, applied}`;
   `diagnosis.get {task_id}` returns the diagnosis of the current wait, whether one runs, and why
   the last attempt failed. The task page shows it under the wait reason, with the evidence, what
   Switchyard did, a button to send a suggestion to the lead, and a bug report to copy.
7. **Switchyard bugs are reported, not worked around.** The prompt tells the diagnostician not
   to make the agents shrink their work around a Switchyard limit; Switchyard never patches itself
   at runtime. The bug report is for the user to file or to start as a task on Switchyard's own
   repository, which goes through review, validation and the user's approval like any other.

## Consequences

- A stop costs one extra agent turn on another provider; the budget per task bounds it.
- A diagnosis never approves, completes, commits, answers a permission request or stops anything.
- Stage 2 (not built): the user may start a fix task on Switchyard's repository from a bug report
  with one click; a `team_faults.rs` case is written first, as the project's rules require.
