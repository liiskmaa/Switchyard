# ADR 0057: Default team budgets and the lead's budget summary

- Status: accepted for review (2026-12-07). Token efficiency P0, phase 1 (controls C1 and C7 of the
  P0 investigation). Builds on ADR 0053 (usage attribution) and ADR 0054 (the S4 budget attention).

## Context

ADR 0053 measured every team's usage, but cost and token limits were off by default. The P0
investigation of the operator's own teams found:
- completed missions used at most $18.17 and 2.64M tokens;
- runaway missions used 5.9M–86M tokens (up to $71 estimated; one turn alone used 25.9M);
- the paused self-development team used 10.8M tokens ($13.72 estimated) without finishing.

Nothing stopped a runaway team before the user noticed it. The lead got one line of usage and no
sign of how close the team was to any limit, so it couldn't steer by it.

## Decision

1. **Every new team gets a budget.**
   - At start, Core fills what the project's settings leave unset (`Limits::with_default_budget`):
     - `DEFAULT_MAX_COST_USD` = $25 (estimated at API prices; Claude's turns only);
     - `DEFAULT_MAX_TOKENS` = 10,000,000 (measured; every provider that reports counts).
   - **Why these values:**
     - Both lie above every completed mission ($18.17, 2.64M), so no observed successful mission
       would have stopped.
     - Both stop the observed runaways early: at 10M instead of 86M tokens, and at $25 instead of
       $71.
     - Both are set because neither covers a mixed team alone:
       - the cost budget doesn't see Codex or Gemini;
       - the token budget counts cache reads at full weight.
   - A project can set its own values (Projects → Agent teams → *Budget for new teams*). An empty
     field means the default; a value must be positive.
   - A project can't turn budgets off: there is no "no budget" for a new team.
2. **At 80% of either budget** (`BUDGET_WARN_PERCENT`), the pure decision function records
   `organization.budget_warning` once per budget revision. The user sees it in the journal, the
   activity stream and the team page's budget card. The lead sees a warning line in its budget
   section. ADR 0054's S4 attention already gave the same 80% signal.
3. **At 100% no new work starts.**
   - The team waits with "Raise this team's budget to continue". This is ADR 0053's existing check
     in `schedule()`.
   - A running turn is not interrupted: usage arrives when a turn ends (see Limitations).
   - Resume doesn't lift it: `schedule()` waits again.
4. **Only the user's explicit raise changes a running team's budget.**
   - `organizations.set_budget {task_id, max_cost_usd?, max_tokens?, expected_revision}`
     (`Input::SetBudget`):
     - is refused unless `expected_revision` is the current `budget_revision` (a compare-and-swap,
       so a stale form can't raise it);
     - refuses a non-positive value, an empty change and a finished team;
     - never removes a budget (a missing field keeps its value).
   - Each change increments the revision and journals `organization.budget_changed` with
     `{before, after, revision, by: "user"}`.
   - A team waiting at a spent budget continues when the new budget is no longer spent. The raise
     is the authorization; any other spent limit still holds it.
   - **No silent change:** `Input::SetLimits` (a project settings change) reaches a running team's
     other limits but keeps its budget.
   - An agent can't raise a budget: directive fields outside the format are ignored and reported
     back to the lead as unexpected, and no directive input changes limits.
   - The budget, its revision and the warning's revision live in the team's stored state, so they
     survive restarts. Teams started before this change keep their (absent) budgets and their
     history; nothing is backfilled.
5. **The lead's budget section** (`usage::budget_summary`, replacing ADR 0053's `budget_line`) is
   rebuilt from the journal before every supervision turn (`Reports.usage`), never stored. It
   gives:
   - the mission's tokens: used, the budget, the percentage and what is left, then uncached input,
     cached input and output;
   - the cost as an API-price estimate of Claude's turns, a lower bound when Codex or Gemini turns
     are in it;
   - consumption by member (the top six by tokens, the rest summed);
   - a warning or spent line.

   It says that Switchyard enforces the budget, that the lead can't raise it, and that the lead
   must not ask members for usage. It is a few lines, never the turns behind them.
6. **The UI:**
   - the team page's budget card: percentages from Core, tokens labelled measured and cost
     labelled estimated, and the state (warning, used up);
   - *Change budget…*, which sends only the changed values with the revision shown, and displays
     Core's answer or refusal;
   - the usage tables split uncached input, cached input and output.

## Limitations

- **Enforcement happens at turn boundaries.** Claude, Codex and Gemini report a turn's usage when
  it ends, so one long turn can overshoot the budget. The observed worst was one turn of 25.9M
  tokens. Per-turn ceilings and live telemetry are phase 2.
- **Mixed teams:**
  - the cost figure counts only Claude's estimates;
  - the token figure counts cache reads like fresh input, which overstates the cost of
    cache-heavy Claude turns relative to Codex;
  - turns that report no counts aren't counted at all; the figures are lower bounds, and say so.
- The estimate is API list price, not what a subscription pays; no provider reports billing.

## Consequences

- A team that would have run away now stops at a known point and asks the user.
- The user decides every raise, and every raise is in the journal.
- New tests:
  - pure (`organization/tests.rs`, `usage.rs`): defaults, the warning once per revision, the stop,
    Resume not lifting it, revision checks and refusals, settings not touching the budget,
    directives not changing it, and the summary's mixed, unavailable, partial, warning and spent
    wording;
  - Core (`tests/organizations.rs`): warning, stop, settings change, Resume and restart without a
    reset, a stale raise refused, the raise continuing the team, and the lead's summary.
