// The team's budget (ADR 0057): what is used of each budget, measured or
// estimated, and the user's explicit raise. Every figure and the outcome of a
// raise come from Core; this component only asks.
import { useState } from "react";
import { Button, ErrorNotice } from "../../components/ui";
import { toCoreError, type CoreRequestError } from "../../lib/core";
import type { OrganizationInfo } from "../../types/protocol";
import { setBudget } from "./api";
import { budgetLines, budgetState, raiseChange } from "./usage";

type Phase =
  | { kind: "closed" }
  | { kind: "editing"; tokens: string; cost: string; error?: string }
  | { kind: "sending" }
  | { kind: "done"; text: string }
  | { kind: "failed"; error: CoreRequestError };

const num = (v: unknown) => (typeof v === "number" ? String(v) : "");

export function BudgetCard({ o, onChanged }: { o: OrganizationInfo; onChanged: () => void }) {
  const [phase, setPhase] = useState<Phase>({ kind: "closed" });
  const total = o.usage.breakdown?.total;
  const state = budgetState(o.usage);
  const finished = o.status === "done" || o.status === "cancelled";
  const revision = o.usage.budget_revision ?? 0;

  const send = async (tokens: string, cost: string) => {
    const r = raiseChange(tokens, cost, o.limits);
    if ("error" in r) {
      setPhase({ kind: "editing", tokens, cost, error: r.error });
      return;
    }
    setPhase({ kind: "sending" });
    try {
      const res = await setBudget(o.task_id, r.change, revision);
      const after = res.organization;
      const lines = after?.usage.breakdown ? budgetLines(after.limits, after.usage.breakdown.total, after.usage) : [];
      const resumed = after && state === "spent" && !after.usage.budget_spent;
      setPhase({
        kind: "done",
        text: `Core set the budget (revision ${after?.usage.budget_revision ?? "?"}): ${lines.map((l) => l.label).join("; ")}.${resumed ? " The team continues." : after?.usage.budget_spent ? " It is still used up, so the team keeps waiting." : ""}`,
      });
      onChanged();
    } catch (e) {
      setPhase({ kind: "failed", error: toCoreError(e) });
    }
  };

  return (
    <div className={`budget-card budget-card-${state}`} aria-label="Team budget">
      <p>
        <strong>Budget</strong>
        {state === "spent"
          ? " · used up: no new work starts until you raise it."
          : state === "warning"
            ? " · 80% or more used: the lead was told to narrow the work. At 100% the team stops until you raise it."
            : ""}
      </p>
      {total ? (
        <ul className="usage-budget">
          {budgetLines(o.limits, total, o.usage).map((l) => (
            <li key={l.label} className={l.lowerBound ? "muted" : undefined}>
              {l.label}
            </li>
          ))}
        </ul>
      ) : (
        <p className="muted small">Usage is not available from this Core.</p>
      )}
      {phase.kind === "closed" && !finished ? (
        <div>
          <Button
            variant={state === "spent" ? "primary" : "default"}
            onClick={() => setPhase({ kind: "editing", tokens: num(o.limits.max_tokens), cost: num(o.limits.max_cost_usd) })}
          >
            Change budget…
          </Button>
        </div>
      ) : null}
      {phase.kind === "editing" ? (
        <form
          className="budget-raise"
          onSubmit={(e) => {
            e.preventDefault();
            void send(phase.tokens, phase.cost);
          }}
        >
          <label>
            Token budget (measured)
            <input
              inputMode="numeric"
              value={phase.tokens}
              onChange={(e) => setPhase({ ...phase, tokens: e.target.value })}
            />
          </label>
          <label>
            Cost budget, $ (estimated, Claude only)
            <input inputMode="decimal" value={phase.cost} onChange={(e) => setPhase({ ...phase, cost: e.target.value })} />
          </label>
          <Button type="submit" variant="primary">
            Set budget
          </Button>
          <Button variant="ghost" onClick={() => setPhase({ kind: "closed" })}>
            Cancel
          </Button>
          <p className="muted small">
            Only this team changes. A higher budget lets the team spend more before it stops again; Switchyard never
            raises or resets it for you.
          </p>
          {phase.error ? <p className="small">{phase.error}</p> : null}
        </form>
      ) : null}
      {phase.kind === "sending" ? <p className="muted small">Asking Core…</p> : null}
      {phase.kind === "done" ? (
        <p className="small">
          {phase.text}{" "}
          <Button variant="ghost" onClick={() => setPhase({ kind: "closed" })}>
            OK
          </Button>
        </p>
      ) : null}
      {phase.kind === "failed" ? (
        <div>
          <ErrorNotice title="Core did not change the budget" message={phase.error.message} code={phase.error.code} />
          <Button variant="ghost" onClick={() => setPhase({ kind: "closed" })}>
            OK
          </Button>
        </div>
      ) : null}
    </div>
  );
}
