# ADR 0053: Usage attribution and mission budgets

- Status: accepted for review (2026-12-05). Phase 1, step S3 of the mission-supervision plan
  (`docs/architecture/mission-supervision-plan.md`), after S2 (ADR 0051) and S1 (ADR 0052). S4 and
  S5 move to ADRs 0054 and 0055.

## Context

Every adapter already journals one turn's usage on `agent.turn_completed`:
- `usage`: input (cache reads and writes included), cached input, output, reasoning and total
  tokens;
- `turn_cost_usd`: Claude's price of the turn at API rates.

The per-turn figures are computed differently by each adapter:
- **Claude:** `model_usage_since_last_result`. The session's running `total_cost_usd` is kept apart
  as `cost_usd` and never summed.
- **Codex:** the `last` figures of `thread/tokenUsage/updated`, summed within the turn.
- **Gemini:** ACP's `usage` on the turn result.

`tasks/usage.rs` summed them per task. Three gaps remained (plan G8):
- The team budget (`OrgState.tokens` and `cost_usd`) was added up event by event. It missed failed
  and interrupted lead turns, side checks, and member turns whose assignment had ended first.
- Nothing said which member, role, team task or model a turn belonged to.
- Unreported usage was indistinguishable from none.

## Decision

1. **The journal is the only record.** Usage is never stored a second time.
   - The pure `switchyard_tasks::usage` turns one session's `agent.turn_started` and
     `agent.turn_completed` events into turns, then adds them up (`Totals`) and groups them
     (`breakdown`).
   - Core's `tasks/usage.rs` reads the events and attributes each turn.
   - The same journal gives the same figures after a restart. Each turn is read once, so a replay
     cannot add it twice.
2. **What a turn is.**
   - Every completion is a turn: `completed`, `failed` (not successful, not interrupted) or
     `interrupted`.
   - A start without a completion is `running` while the session is live, and `unrecorded` once it
     ended (the CLI died or was stopped mid-turn). An unrecorded turn's usage is unavailable.
   - A message queued while a turn ran counts as a start. If a CLI folds it into the running turn,
     the extra start shows as unrecorded: an "unavailable" mark, never an invented number.
3. **Measured, estimated, unavailable.**
   - **Tokens are measured:** a turn's counts as its CLI reported them. A turn without counts adds 1
     to `turns_without_tokens`, never 0 tokens. `Coverage` is `measured`, `partial` (the sum is a
     lower bound) or `unavailable`.
   - **Cost is an estimate:** `estimated_cost_usd` sums Claude's API-price estimates and is `None`
     when no turn reported one (Codex and Gemini never do). `turns_without_cost` counts the gaps.
   - **Billing is unavailable:** no provider reports what an account was charged. Under a
     subscription login, Claude's estimate is not a charge.
4. **Attribution.** The sessions are the existing set: the task tree's assignments, the team
   workspace's sessions while the workflow ran, and the side workspace. A session that served
   several assignments, as a retry that resumed it does, is split at each `task.assignment_started`.

   | Turn of | member | role | team task | provider and model |
   |---|---|---|---|---|
   | an assignment | team assignments: `organization.work_started.assignment_id` (new, additive); older events matched in order, the n-th work turn on a team task being its n-th `org:` assignment, since both are written in one transaction | assignment role | `org:<key>#n` | session (the model the CLI reported, else the one requested) |
   | a supervisor session | `OrgState.supervisor_sessions` (new; every session a supervisor ran), else its current session | `lead` or `supervisor` | — | session |
   | a side-workspace session | none | `check` (goal check, diagnostician or task supervisor; the records do not tell them apart) | — | session |
   | anything else in the team's workspace | none | `other` (an operator's session); for a team started before supervisor sessions were recorded, `supervisor` with no member | — | session |

   A member or model the records do not name is `None`, never guessed.
5. **Retries.**
   - A member turn is a retry when it is the first turn of an assignment whose previous assignment
     of the same role on the same task ended `failed` (a failed turn, or no usable report). A review
     after a failed implementation is not a retry.
   - A supervisor turn is a retry when it follows a failed, interrupted or unrecorded turn of the
     same session (the team asks the same checkpoint again).
   - Retries are turns like any other: they are counted once and also summed in `retried_tokens`.
     Failed and interrupted turns' tokens are summed in `unsuccessful_tokens`.
6. **Budget.**
   - Before every team decision, `decide_in_tx` sets `OrgState::set_usage` with the journal's total
     for the team, inside the decision's own transaction.
   - Every decision that can start work (`schedule`'s `spent_budget` check comes before any
     supervision or work turn) therefore sees every turn that ended before it: member and lead
     turns, failed, interrupted and retried ones, and side checks.
   - The token limit is checked against measured tokens: a lower bound when turns lack counts. The
     wait reason says so ("at least: N turns reported no token counts").
   - The cost limit is checked against API-price estimates only. With Codex or Gemini members, it
     covers only the Claude turns, and the UI says how many turns have no estimate.
   - Nothing is invented to enforce a limit. The policy is deterministic: enforce on what was
     measured, and show what was not.
   - The incremental `Input::Usage` is removed. A turn's usage reaches the budget only through the
     journal.
   - A change of usage alone is not a decision: it is not written. Writing it would move the record's
     update time, which is the watchdog's idle clock.
   - A cost limit with no estimate yet (a Codex or Gemini team) is reported as "cannot be checked
     yet", never as $0.
7. **Views.**
   - `organizations.get` `usage.breakdown` (additive): `total`, `members`, `models`, `sessions`.
     `usage.tokens` and `usage.cost_usd` are the current journal figures.
   - `tasks.get` `usage.totals` (additive).
   - The team panel has a collapsed "Usage" section:
     - the mission total;
     - each limit, used and left;
     - one row per member and one per provider and model: turns by outcome, input (cached),
       output, total and estimated cost.

     "≥" marks a lower bound, and "unavailable" replaces a missing figure.
   - The lead's prompt gets one line under "Limits Switchyard enforces" (`usage::budget_line`): the
     measured total, the turn count, whether it is a lower bound, and the limits left. It gets no
     history and no per-member detail.

## Consequences

- Failed lead turns can no longer escape the budget. A member turn whose assignment ended before
  the team saw it still counts.
- A team decision reads the team's turn events. That is a few indexed queries per session, and
  decisions are rare (turn ends, checkpoints, watchdog ticks).
- Limits only become stricter: totals now include turns that were missed before.
- Cost of a decision: the breakdown is rebuilt in each decision's transaction, and on each
  `organizations.get`. It reads the team's sessions' events by session (the type filter is not
  indexed). This is fine for the team sizes in use. A per-session cache up to a known seq is the
  follow-up if long missions make it slow.
- Known edges (follow-ups):
  - the team workspace's sessions are found by the workflow's time window. An older workflow on the
    same workspace that never recorded an end would also include the new team's sessions;
  - a replaced side workspace drops the old one's sessions from the total;
  - repeated notes to a running agent can each leave an unrecorded start.
- Not done (scope): forecasting, per-provider pricing tables, billing integration, and telling
  goal-check, diagnostician and task-supervisor sessions apart (they share the side workspace;
  recording the purpose at start would allow it). Per-member token limits are not added either.
- Tests:
  - `switchyard-tasks`:
    - `usage`: turn outcomes and missing usage, unavailable vs zero, groups add up, the supervisor's
      line;
    - `organization`: a measured token budget stops new work and names the lower bound; the cost
      limit counts estimates only.
  - `switchyard-core --test organizations`:
    - `usage_is_attributed_to_members_tasks_and_models_and_adds_up`: two providers, two tasks, a
      failed and retried member turn in a resumed session split by assignment, cached vs ordinary
      input, Codex without cost; members = models = total = the journal's own sum = the task's
      usage; one prompt line;
    - `a_failed_lead_turn_counts_against_the_token_budget`;
    - `a_turn_without_a_recorded_end_is_counted_as_unavailable_usage`;
    - the restart test checks identical totals across a restart;
    - the interruption test checks an interrupted turn without counts and the lead's lower-bound
      wording.
  - `usage.test.ts`: the desktop never shows a missing figure as 0; lower bounds and budget left.
