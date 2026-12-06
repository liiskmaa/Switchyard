// Wording of usage figures (ADR 0053): measured tokens, estimated cost,
// unavailable when nothing was reported. A missing figure is never shown as 0.
import { formatTokens } from "../../lib/format";
import type { UsageTotals } from "../../types/protocol";

function ended(t: UsageTotals): number {
  return t.turns - t.running;
}

/** Measured tokens: "—" before any turn ended, "unavailable" when no turn reported counts, "≥ n" when some did not. */
export function tokensText(t: UsageTotals, n: number = t.total_tokens): string {
  if (ended(t) === 0) return "—";
  if (t.turns_without_tokens >= ended(t)) return "unavailable";
  return `${t.turns_without_tokens > 0 ? "≥ " : ""}${formatTokens(n)}`;
}

/** Claude's API-price estimate; "unavailable" when no turn reported one (Codex, Gemini). */
export function costText(t: UsageTotals): string {
  if (ended(t) === 0) return "—";
  if (t.estimated_cost_usd == null) return "unavailable";
  return `${t.turns_without_cost > 0 ? "≥ " : ""}$${t.estimated_cost_usd.toFixed(2)}`;
}

/** "3 turns · 1 failed · 1 retried". */
export function turnsText(t: UsageTotals): string {
  const parts = [`${t.turns} ${t.turns === 1 ? "turn" : "turns"}`];
  const add = (n: number, label: string) => {
    if (n > 0) parts.push(`${n} ${label}`);
  };
  add(t.failed, "failed");
  add(t.interrupted, "interrupted");
  add(t.unrecorded, "without a recorded end");
  add(t.retried, "retried");
  add(t.running, "running");
  return parts.join(" · ");
}

export interface BudgetLine {
  label: string;
  /** True when some turns reported nothing: the used figure is a lower bound. */
  lowerBound: boolean;
}

/** The team's token and cost limits against what was measured. */
export function budgetLines(limits: Record<string, unknown>, t: UsageTotals): BudgetLine[] {
  const out: BudgetLine[] = [];
  const maxTokens = typeof limits.max_tokens === "number" ? limits.max_tokens : null;
  const maxCost = typeof limits.max_cost_usd === "number" ? limits.max_cost_usd : null;
  if (maxTokens !== null && ended(t) > 0 && t.turns_without_tokens >= ended(t)) {
    out.push({ label: `Token limit ${maxTokens.toLocaleString()}: no turn reported token counts`, lowerBound: true });
  } else if (maxTokens !== null) {
    const left = Math.max(0, maxTokens - t.total_tokens);
    const lowerBound = t.turns_without_tokens > 0;
    out.push({
      label: `Token limit ${maxTokens.toLocaleString()}: ${lowerBound ? "at least " : ""}${t.total_tokens.toLocaleString()} used, ${lowerBound ? "at most " : ""}${left.toLocaleString()} left`,
      lowerBound,
    });
  } else {
    out.push({ label: "No token limit", lowerBound: false });
  }
  if (maxCost !== null && t.estimated_cost_usd == null) {
    out.push({
      label: `Cost limit $${maxCost.toFixed(2)} on API-price estimates: no turn reported an estimate, so it cannot be checked`,
      lowerBound: true,
    });
  } else if (maxCost !== null) {
    const used = t.estimated_cost_usd ?? 0;
    const lowerBound = t.turns_without_cost > 0;
    out.push({
      label: `Cost limit $${maxCost.toFixed(2)} on API-price estimates: ${lowerBound ? "at least " : ""}$${used.toFixed(2)} used, ${lowerBound ? "at most " : ""}$${Math.max(0, maxCost - used).toFixed(2)} left${lowerBound ? ` (${t.turns_without_cost} turns have no estimate)` : ""}`,
      lowerBound,
    });
  }
  return out;
}
