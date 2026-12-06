# ADR 0055: Supervised intervention

- Status: accepted for review (2026-12-06). Phase 2, step S5 of the mission-supervision plan
  (`docs/architecture/mission-supervision-plan.md`), after S4 (ADR 0054).

## Context

S4 (ADR 0054) made Switchyard see what a team's members do: a failing command repeated with nothing
changed, a stalled turn, a very long command, failed turns in a row. It only reported them. Plan gap
G9 remained: nobody could act on a member's work except through the lead's verdicts on reported
work (ADR 0035), the user's Pause, Stop and message to the lead, and the ADR 0036 interrupt for
out-of-scope changes and failed tool operations.

Two constraints shape what an intervention can be:
- **One session at a time.** The lead never runs while a member works, so it cannot stop a running
  member. Only Core (from what it sees) and the user can act on a running turn.
- **A per-command kill does not exist.** Stopping one child process of a CLI needs process-tree
  tracking. The verified equivalent is interrupting the turn (plan, risks).

## Decision

1. **Four bounded actions** (pure `switchyard_tasks::organization::intervene`):

   | Kind | What it does | What it keeps | Refused when |
   |---|---|---|---|
   | `interrupt` | ends the member's running turn (its open assignment, as ADR 0036 does); the reviewer gets an `Observed` checkpoint and reviews the interrupted work | files in the workspace, the session, the task | the task has no running turn, or it is already being interrupted |
   | `retry` | the task is `ready` again: attempts reset, one more turn past the task's turn limit, past the correction limit; the owner's provider's out mark (ADR 0049) is cleared unless it ends at a known reset time (then the retry waits for it); an instruction says the user approved it | everything; the task runs under the same policies | not `reported`/`ready`, a coordination task, already retried `MAX_RETRIES_PER_TASK` (2) times |
   | `cancel` | the task and its open subtasks are cancelled (their M6 tasks too); the reviewer is told | files | anything in it is being worked on ("interrupt the turn first") |
   | `reassign` | another specialist owns the task; its turn counters restart | the task's key, M6 task and assignment history | the task is being worked on; the target is not a specialist |

   - A retry, reassign or cancel of reported work removes its pending review from its supervisor's
     queue. The supervisor sees the user's decision in the shared context, so its verdict on the old
     report cannot fail its directive.
   - Work its supervisor is reviewing right now is refused: "try again when its turn ends".

   None of them deletes anything, changes a permission, answers an approval, merges or delivers.

2. **Authorization** (`intervene::authority`):

   | Requested by | interrupt | retry | cancel | reassign |
   |---|---|---|---|---|
   | the user (`organizations.intervene`) | their request | their request | their request | their request |
   | Switchyard: a repeating failing command (S4 `repeating`) | **automatic** | — | — | — |
   | Switchyard: a stalled turn or a command past `long_command_ms` | **the user approves** | — | — | — |
   | a supervisor (its directive's `interventions`) | — | **the user approves** | — | — |

   - An agent's request is never an authorization. A supervisor already cancels, corrects and
     reassigns the work it reviews with its verdicts. `retry` is what its verdicts cannot do, because
     it lifts Core's guards.
   - Other kinds in a directive reject the directive (a misuse the supervisor must learn). A retry
     that cannot be done now (the limit, work running) is dropped with a verified context note; the
     rest of the directive stands.
   - The automatic interrupt is the only action Switchyard takes by itself. It requires a demonstrable
     loop: the same command failed `repeat_min` (3) times in a row with no file change and no
     successful command between the runs. Its effect matches the existing ADR 0036 interrupt: the
     work is kept and the lead decides.
   - **Duration alone never interrupts.** A long command or a silent turn is proposed with its
     evidence and consequences, and waits for the user.
3. **The record.**
   - Each intervention is an `Intervention` in `OrgState.interventions` (with `intervention_seq`).
     These are `#[serde(default)]`, so older team states load unchanged.
   - Fields: `id`, `kind`, `task`, `to?`, `requested_by` (`user`, `core{signal}`,
     `supervisor{agent}`), `reason`, `evidence`, `consequences` (computed by Core and shown before
     approval), `condition?`, `status`, `requested_ms`, `decided_ms?`, `decided_by?` (`the user` or
     the automatic rule's text), `outcome?`.
   - Statuses:
     - `awaiting_approval`;
     - `approved`: authorized; an interrupt stays here until its turn has ended;
     - `executed`;
     - `rejected`;
     - `failed`: Core could not carry it out (`Input::InterventionFailed`);
     - `withdrawn`: its condition no longer held.
   - Every open record and the latest 50 settled ones stay in the state. Every status change is
     journaled as `organization.intervention`, in the decision's own transaction.
4. **Idempotency and races.**
   - A Switchyard request carries a `condition` key: `repeating:<assignment>`,
     `long_command:<assignment>:<start>` or `silent:<assignment>:<since>`. A condition that was
     already handled, in any status, is never requested again, so a declined proposal stays declined
     for that turn.
   - A request equal to an open one (the same kind, task and target) is a no-op, such as a double
     click. The user's own request for something already proposed is their approval of that
     proposal.
   - An interrupt records the task's turn it is about (`turn`, the task's turn count). A later turn
     of the same task, for example an automatic retry started in the same decision, never inherits
     it: approval of it is withdrawn, and an approved one is settled.
   - Deciding a proposal again the same way is a no-op. A contradicting decision on a settled one is
     refused.
   - Approval re-checks the precondition on the state as it is then. A turn that ended, or a task
     that changed, withdraws the intervention with the reason.
   - After every decision, `intervene::settle` checks two things:
     - **The turn ended:** the turn the interrupt is about is no longer the running one (it ended, or
       a new turn of the task started). An approved interrupt becomes `executed` with how the turn
       ended, and a proposal becomes `withdrawn`.
     - **The team is done or cancelled:** what is still open becomes `withdrawn`.
   - An approved interrupt whose turn ended on its own before Core reached it is also `executed`:
     the turn has ended.
   - A failed interrupt is `failed` and clears the `interrupting` flag, so the turn can be
     interrupted again. Its queued note to the reviewer is removed, and a verified context entry says
     that the interrupt did not happen.
   - Pruning old settled records never drops one changed in the same decision, so every change is
     journaled.
5. **Restart.**
   - The state is the stored team record, so a proposal survives a Core restart (test).
   - The restart interrupts the running turn (the existing rule). That settles an interrupt for it
     as `executed` and withdraws a proposal for it.
6. **Where requests come from.**
   - **The watchdog loop** (ADR 0045, every 30 s): for a team whose open work step is `running`
     (not paused), its pure finding `repeating_command`, `long_command` or `silent_agent` becomes an
     `Input::Intervene` from Core. The stuck card's `remedy_applied` says what was done ("Interrupted
     the turn; the lead decides next." or "Proposed interrupting the turn: approve or decline it in
     the team panel.").
   - **The lead's directive:** `"interventions": [{"kind": "retry", "task", "reason", "evidence?"}]`,
     for tasks in its scope. The prompt explains it, and the plain retry rules.
   - **The user:** `organizations.intervene`.
   - A team that cannot run anything while a retry proposal waits says so in its wait reason:
     "Proposed interventions wait for your decision: …; approve or decline them in the team panel's
     Interventions section". A decision on it continues a team that waited only for it, as a scope
     decision does.
   - The stuck card's text names only what the organization actually recorded.
   - Proposals and decisions are also context entries (`proposal`, `decided`, `verified`
     observations), so the lead sees them at its next checkpoint.
7. **Protocol and UI** (additive; `PROTOCOL_VERSION` stays 4):
   - `organizations.intervene {task_id, kind, key, to?, reason?}` and
     `organizations.decide_intervention {task_id, id, approve}`, both returning `{organization}`;
   - `organizations.get` `interventions`;
   - the event `organization.intervention`.

   The team panel's "Interventions" section has three parts:
   - each proposal, with who asked, why, the evidence, what happens, and Approve or Decline;
   - "Interrupt the running turn", with an in-place confirmation that states the consequences;
   - a history with every status and outcome.

   The user's retry, cancel and reassign are available over IPC. Their buttons belong to the S6
   member table.
8. **Pause** is the existing team Pause: the running turn finishes and nothing new starts. Resume
   restores the same state (test). There is no per-member pause, because one session runs at a time.

## Consequences

- A looping member stops burning turns within one watchdog interval, and the lead decides with
  the evidence. A long build or a quiet turn is never stopped without the user.
- Every action is attributable (requested by, decided by), explained before approval, and in the
  journal and the team's history.
- **Known limits (deferred):**
  - **Teams only.** An engineering workflow step that loops is still only reported (ADR 0054); its
    supervisor box and Resume are the user's tools there.
  - **No per-command stop.** An interrupt ends the turn, and the CLI's own interrupt decides how fast
    a running command stops. With the fakes it is after the command returns.
  - **A paused team's** running turn is not auto-interrupted, because the watchdog only looks at
    running teams.
  - **The plan's other verbs are not added:** status request, ask a member, priority. The user's
    message to the lead (`organizations.instruct`) remains the way to ask.
  - **UI buttons** for the user's retry, cancel and reassign are left to S6 (IPC exists).
- **Tests:**
  - `switchyard-tasks`, `organization::tests::interventions` (12 tests):
    - automatic loop interrupt once, settled when the turn ends;
    - long command and stall proposals, approve, decline, no repeat;
    - the race: withdrawn, a late approval refused, an approved interrupt settled by a turn that
      ended first;
    - a new turn of the same task never inherits an interrupt;
    - the user's request approves a matching proposal;
    - an intervention on reported work replaces its pending review, and work under review is
      refused;
    - an agent's request is never authorization;
    - a retry runs again and is bounded;
    - the user's cancel and reassign wait for the turn;
    - a failed interrupt;
    - restart (serde) and a stopped team;
    - pause then resume.
  - `switchyard-core --test organizations`, through the fakes:
    - `a_member_repeating_a_failing_command_is_interrupted_once_and_the_lead_decides`: the held tool
      request asked and was not approved;
    - `a_long_command_is_only_proposed_and_the_users_approval_interrupts_it`;
    - `a_proposal_whose_turn_ends_first_is_withdrawn_and_a_late_approval_does_nothing`;
    - `a_leads_retry_waits_for_the_user_across_a_restart_and_the_policy_still_asks`;
    - `the_users_interrupt_reassign_and_cancel_keep_history_and_leave_nothing_running`.
  - `interventions.test.ts`: wording and ordering.
- **Pre-existing intermittent failures** (not S5): with `team_faults` at full parallelism (not the
  documented `--test-threads=4`), `review_interrupted_by_restart` fails intermittently. The review
  step's assignment can find the task still `assigned` after a restart. It reproduced on the S4
  commit `e83a45c`: 2 of 5 runs failed, together with `review_stopped_by_user`,
  `review_without_report` and `a_team_idle_past_its_lifespan_is_stopped_and_its_workspace_kept`. The
  code involved (`tasks/assign.rs`, the reactor, restart recovery) is unchanged by S5. With
  `--test-threads=4` the file passes.
