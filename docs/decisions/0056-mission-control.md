# ADR 0056: Mission Control

- Status: accepted for review (2026-12-06). Phase 2, step S6 of the mission-supervision plan
  (`docs/architecture/mission-supervision-plan.md`), after S5 (ADR 0055).

## Context

S1–S5 gave Core what a supervisor needs:
- members' full reports (ADR 0052);
- a command ledger with redaction (ADR 0051);
- usage per member (ADR 0053);
- each task's work state and signals (ADR 0054);
- bounded interventions (ADR 0055).

The team panel showed most of it, but spread over cards. The user's retry, cancel and reassign
existed only over IPC. The plan (§3.8) asked to reorganize the existing team page, not to build a new
dashboard:
- a mission strip;
- a member table with actions;
- an agent drawer;
- a filterable team activity stream.

## Decision

1. **Layout of the team panel**, top to bottom:
   - the team flow;
   - the Interventions card (proposals waiting for the user: "needs you" first);
   - **Mission Control**: the strip, the member table, the drawer of the member opened, and the
     activity stream;
   - live activity and the goal check.

   The role board moves into a collapsed "Work by role" section, because the member table replaces
   it as the primary view. Nothing else is removed.
2. **Mission strip:**
   - the objective and the team's state;
   - accepted, cancelled and open work subtasks out of the total (coordination excluded), never a
     percentage;
   - the elapsed time ("ran …" once ended);
   - measured tokens (ADR 0053 wording: "unavailable", "≥");
   - attention counts from the S4 assessment, and the number of proposals waiting for the user.
3. **Member table:** one row per member, about its running task, else its most pressing open one.
   - Its status is the S4 work state in the brief's categories: working, blocked, waiting, stalled,
     finished or idle.
   - Then the reason, the signals, the running command and its age, the last activity and the
     member's measured tokens.
   - A member's own "blocked" or question is labelled as its claim ("Reports a blocker").
   - A supervisor checking work shows as "Reviewing …".
4. **Which actions are possible is Core's answer.** `organizations.get` gives each task:
   - `actions: [{kind, refused?}]`: each of interrupt, retry, cancel and reassign, with the reason
     Core would refuse it now;
   - `reassign_to`: the members a reassignment may name;
   - `retries`.

   These are computed by the pure `intervene::user_options`, which calls the same `precondition`
   that guards `organizations.intervene`. React does not repeat the rules (a test compares the
   options with the outcome of real requests). The table shows only the available actions; the
   drawer also lists the unavailable ones with their reasons. The field is additive:
   `PROTOCOL_VERSION` stays 4, and an older Core sends no options, so nothing is offered.
5. **An action:**
   - It opens an in-place confirmation that says what happens and what is kept.
   - Reassign asks for the new owner. An optional reason reaches the team.
   - The pure reducer `features/workflows/action.ts` runs one request at a time:
     - nothing is sent without a confirmation;
     - a second click finds the request on its way;
     - closing cannot drop a request that is on its way;
     - a result appears only from Core's answer.
   - The shown result is the status of the intervention record Core returned (for example "Carried
     out", "Approved, being carried out" or "Failed: …"), or Core's refusal with its code. The
     panel's other controls (Pause, Stop, proposals) wait while a request is on its way.
   - **Stale data:** if the task changes while the confirmation is open and Core would now refuse,
     the confirmation says so with Core's reason and cannot be sent. Core checks again on every
     request in any case.
   - Escape closes a confirmation; focus moves to it when it opens.
6. **Agent drawer** (opened from the member's name, one at a time; a member's subtasks as tabs):
   - the work state;
   - "What you can do";
   - the member's latest structured report as claims: findings, blockers, open questions, tests it
     says it ran, files it says it changed;
   - supervisory findings with their basis (S4 attention, verified context entries);
   - the task's interventions;
   - a timeline of its assignments;
   - usage per session;
   - the S2 command ledger for a chosen turn, redacted by Core and reused as is.

   Changed files are the member's claim. Members share one workspace, so Core has no per-member Git
   diff; the verified diff remains under Delivery.
7. **Activity stream:** the team's events through the existing `events.list` (task filter, the
   organization's event types and the watchdog's), read in pages of 500.
   - The newest 2,000 are kept. If any were left out, the stream says that only part of the activity
     is shown.
   - The plan's `organizations.activity` method was not needed.
   - Each entry gets a member, a subtask, a kind (work, supervision, interventions, observations,
     team) and a severity (information, needs attention, problem) from its type and payload.
   - The filters are member, subtask, kind and severity; the severity filter means "at least".
   - The text is the existing `describeEvent`.

Calm and dense: plain tables and lists, badges only for states, no charts. Every control is a real
button or select with a label.

## Consequences

- The user can see who works on what, why a member waits or is stuck, what Switchyard and the lead
  found, and what an intervention did, and can retry, cancel, reassign or interrupt from the member
  table or drawer.
- **Visual acceptance (2026-12-06):**
  - **Setup:** the desktop app in dev mode, with a temporary data directory and socket and fake Claude, Codex and
    Gemini. The team was a lead with an analyst, an implementer, a backup and a writer, scripted through the fakes.
  - **Inspection:** accessibility-tree reads of the running app, plus the user's screenshots (`screencapture` is
    not permitted in the agent's environment).
  - **Exercised through the UI, each confirmed by Core:**
    - approving a lead's retry proposal;
    - reassign (default owner, and another owner picked in the select);
    - cancel;
    - retry;
    - Escape closing a confirmation;
    - keyboard activation, with focus moving into the confirmation;
    - a confirmation made stale by another client (disabled, with Core's reason);
    - the activity filters.
  - **Defects found and fixed, each with a vitest case:**
    - the lead showed "No work assigned";
    - activity entries used internal keys;
    - an ended turn showed a raw report code and "waits for review" while waiting for the user's decision, or after a
      retry or reassignment;
    - the strip's attention said "nothing" while a question waited;
    - long descriptions overflowed the drawer;
    - the timeline and command picker showed step keys and suggested per-turn ledgers for a resumed session;
    - usage rows were indistinguishable, and "unavailable" did not say it was the cost;
    - context badges showed raw codes;
    - Core's answer disappeared when the action moved the task to another row.
- **Limits (deferred):**
  - **The team graph's nodes** do not open a member's drawer; the member table's names do.
  - **Interrupt from the member table** was not re-run in the real app: no held turn was left in the session. The
    Core path is covered by the S5 integration test (`the_users_interrupt_reassign_and_cancel_keep_history_and_leave_nothing_running`),
    and the control is the same component as the other actions.
  - **A diagnostician turn on a fake agent** reports "could not diagnose" (ADR 0050, expected with fakes).
  - **The activity stream** reads up to 10,000 events per load; a longer history shows its newest
    2,000. Paged server-side activity (`organizations.activity`) stays deferred until a team needs
    it.
  - **Per-member files changed** come from the member's report (a claim), not from Git.
  - **No per-member pause:** one session runs at a time; the team's Pause stays.
- **Tests:**
  - `switchyard-tasks` `the_users_options_match_what_a_request_would_do`: options while working,
    being interrupted, after the turn, cancelled, and for the objective; each compared with the
    request's actual outcome.
  - `switchyard-core --test organizations`
    `the_users_interrupt_reassign_and_cancel_keep_history_and_leave_nothing_running` now asserts the
    offered options through `organizations.get` before and after the interrupt, and `reassign_to`.
  - vitest:
    - `mission.test.ts`: the strip, work-state categories, member rows, actions from Core's options,
      outcome only from Core's record, stream items and filters, report parsing;
    - `action.test.ts`: confirmation, a single send, refusal, editing, placement;
    - `MissionControl.test.ts`: components rendered with `react-dom/server` in each state (empty,
      confirming, stale, reassign, sending, answered, refused, loading stream, disabled while busy).
