# ADR 0054: Supervisory intelligence: the team's picture before every decision

- Status: accepted for review (2026-12-06). Phase 2, step S4 of the mission-supervision plan
  (`docs/architecture/mission-supervision-plan.md`), after S1–S3 (ADRs 0051–0053).

## Context

Before S4, a supervision prompt held these pieces:
- the agents and their tasks;
- each task's state and its last turn's report state;
- the digests of newly reported work (ADR 0052);
- one usage line (ADR 0053).

It had nothing about what the members actually did across the team (plan gaps G5–G7):
- no member status beyond the task state;
- no repetition detection;
- no difference between a member that waits on another task, a provider, an approval or nothing;
- no per-member usage;
- no prioritised view of what needs attention.

The watchdog (ADR 0045) called an agent `silent_agent` after 20 minutes without session
activity. A 20-minute test command produces exactly that, and the rule also ran before the
approval reminder, so a member waiting for an approval was labelled "silent" too.

A team runs one session at a time. While the lead supervises, no member works, so the lead's
picture is a snapshot taken at its checkpoint. The watchdog and `organizations.get` see members
while they run.

## Decision

1. **One projection, rebuilt every time.**
   - The pure `switchyard_tasks::organization::status` turns Core's facts into an `Assessment`:
     one `TaskStatus` per work task and a prioritised list of `Attention` items.
   - Core's `tasks/status.rs` gathers the facts, per task, for its latest `org:` assignment.
   - Nothing is stored, so the projection is the same after a restart (test).
   - The lead's prompt, `organizations.get` (`team_status`, additive) and the watchdog read the
     same functions.
2. **Facts, only from Core's records.**
   - **The command ledger of the assignment's turn (ADR 0051):** outcome, exit code and times. A
     call with a non-zero exit is a failure.
   - **File changes:** whether a call changes files, and its paths, come from the adapter's own
     classifier (`switchyard_agents::classify(…).category.is_mutation()`). This is
     provider-independent. For Gemini, the request is given the one-time option the ACP classifier
     requires: this only classifies the call and approves nothing.
   - **The session:** its pending approvals, whether its process is attached, and its last
     activity (for an ended assignment, at most its end: a resumed session may serve later work).
     Only the session's tool events after the assignment's `task.assignment_started` are read, in
     pages.
   - **Outcome history:** turns in a row that ended `failed`, from the assignment statuses.
   - **Usage:** the S3 breakdown per member.

   No report text is read here; S1's digests already carry the claims.
3. **Work states** (`WorkState`):
   - `not_started`;
   - `waiting_on {tasks}`: dependencies not accepted yet;
   - `dead_end {tasks}`: a dependency was cancelled;
   - `waiting_provider {provider, until_ms}`: ADR 0049;
   - `proposed`;
   - `working`;
   - `running_command {command, since}`;
   - `waiting_approval {since}`;
   - `stalled {since}`;
   - `agent_gone`;
   - `ended {report}`: the S1 report state;
   - `coordinating`;
   - `accepted`;
   - `cancelled`.

   Rules:
   - Only the task the team is working on can be in `working`, `running_command`,
     `waiting_approval` or `stalled`.
   - A turn whose process is not attached is `agent_gone`, never active. The exception is the
     first `orphan_grace_ms` (1 min) of a turn: Core starts the session after committing the turn,
     so it still counts as starting.
   - A running command or a pending approval is never stalled.
   - `stalled` requires no activity for `silent_ms` (20 min) with nothing running and nothing
     pending.
4. **Signals:**
   - **`repeating`:** the same command (whitespace-normalised, or the same tool and input) failed
     `repeat_min` (3) times in a row, and the run is still current. A succeeded file change or
     any successful shell command ends every run: a shell command may have changed files without
     the ledger knowing, so Switchyard does not claim "no file changed" when it cannot know. Reads
     and searches end nothing. So none of these is a loop:
     - a test re-run after each fix, made with an edit tool or a shell command (`sed -i`);
     - a command that succeeds every time;
     - different commands failing while exploring;
     - a loop that ended in a pass;
     - repeated policy refusals.
   - **`failed_turns`:** at least 2 turns in a row ended without a usable result.
   - **`long_command`:** a command has run for over `long_command_ms` (2 h). It is a fact; whether
     the command hangs is stated as unknown.
   - **`overlap`:** the latest turns of two open tasks with different owners changed the same
     files. This is an inference ("may duplicate or conflict"), named once per pair.
5. **Every statement names its basis:**
   - `fact`: Switchyard's records;
   - `claim`: a member's report, for example its blocker or question;
   - `inference`: a rule applied to facts. The text names the rule.

   Timestamps are given in UTC with their age. There are no progress percentages or completion
   estimates. The one percentage is a limit's measured share, shown only when a limit is set and
   at least 80% used. Usage is measured, a lower bound or unavailable (ADR 0053), never 0 for a
   missing count. A reported task is shown as "its claims are unverified until you check them".
6. **The lead's prompt** gets a "Team status" section (`status::render`, at most
   `STATUS_BUDGET` = 4 KiB; lines that do not fit are counted) before "What needs your attention
   now". It has two parts:
   - "Needs attention", most important first (blocker, then no progress, then warning; facts
     before claims before inferences);
   - one line per member in the supervisor's scope: each open task's state, the command count
     and failures of its last turn, its last activity, and its usage.

   Raw telemetry and command lists are not included. The S1 report files have the detail.
7. **The watchdog reads the same facts** for any open step, in workflows and teams:
   - `repeating_command`: new, no remedy;
   - `long_command`: new, after `long_command_ms`, no remedy;
   - `silent_agent`: now only with no running command and no pending approval.

   An approval wait remains `approval_waiting`.

## Consequences

- The lead sees loops, stalls, waits, dead ends, failed members, overlaps and usage per member,
  each with its evidence, at every checkpoint, within a fixed budget.
- A long build or test is never reported as a stalled agent, by the watchdog or by the lead's
  picture.
- **Nothing intervenes.** S4 interrupts, restarts, reassigns and cancels nothing, and changes no
  permission:
  - A loop in a running turn is shown to the operator (the stuck card) and to the lead at its
    next checkpoint.
  - The existing ADR 0036 observation, three failed tool operations without an exit code, still
    interrupts as before.
  - Turning a severe signal into an interrupting checkpoint, as the plan sketched, is an
    intervention, and it is left to S5 (ADR 0055, which interrupts only a repeating command by
    itself and proposes the rest).
- **Cost:** each supervision turn, `organizations.get` and watchdog pass reads the ledger of each
  task's latest turn and the S3 breakdown. These are indexed reads per session, fine for the team
  sizes in use. They share ADR 0053's follow-up: a per-session cache up to a known seq.
- **Known limits:**
  - **Last turn only.** The ledger of a task's latest turn is used. A loop that spans a failed
    turn and its retry shows as `failed_turns`, not as one longer `repeating` run.
  - **Overlap is lexical.** Paths are compared as each adapter reports them, relative to the
    session's directory. A change made through a shell command (`sed -i`) is not a file change in
    the ledger, so it is not part of the overlap.
  - **Loops are found conservatively.** A loop interleaved with any successful shell command (for
    example `ls` between failing runs) is not reported, because that command may have changed
    files. Such a loop still shows as failed commands and, across turns, as `failed_turns`.
  - **Thresholds are fixed constants** (`status::Thresholds::default`; the watchdog's in
    `watchdog::Limits`). They are not configurable per project.
- **Tests:**
  - `switchyard-tasks`:
    - `organization::tests::team_status`: loops versus re-runs, polling, resolved loops,
      exploring and refusals; long commands and approval waits are never stalled; silence is
      stalled and a dead process is never active; waits on dependencies, cancelled dependencies,
      providers and failed members; overlap, budget and ordering; the section's labels, budget and
      no invented figures;
    - `watchdog::tests::a_running_command_or_a_pending_approval_is_not_silence`.
  - `switchyard-core`:
    - `--test organizations` `the_lead_sees_a_repeating_failing_command_with_its_evidence_across_a_restart`;
    - `--test organizations` `repeated_commands_with_changes_between_or_that_succeed_are_not_loops`;
    - `--test organizations` `gemini_edits_between_failing_runs_are_not_a_loop`;
    - `--test watchdog` `a_long_running_command_is_named_but_never_called_silent`: a 4-second
      command against a 300 ms silence limit. The fakes' shared `sleep MS` command makes the
      command long.
