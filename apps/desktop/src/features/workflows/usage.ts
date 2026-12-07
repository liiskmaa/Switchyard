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
  const lacking = t.turns_without_tokens + (t.turns_partial ?? 0);
  return `${lacking > 0 ? "≥ " : ""}${formatTokens(n)}`;
}

/** Input neither read from the cache nor reported as a cache write (ADR 0058). Turns that did not report their cache writes (Claude before ADR 0058) still have them inside this figure. */
export function otherInputTokens(t: UsageTotals): number {
  return Math.max(0, t.input_tokens - t.cached_input_tokens - (t.cache_write_tokens ?? 0));
}

/** Cache writes: "not reported" when no turn reported them, "≥ n" when some did not. */
export function cacheWriteText(t: UsageTotals): string {
  if (ended(t) === 0) return "—";
  if (t.cache_write_tokens == null) return "not reported";
  return `${(t.turns_without_cache_write ?? 0) > 0 ? "≥ " : ""}${formatTokens(t.cache_write_tokens)}`;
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

/** Core's percentages of each budget (ADR 0057); absent from older Cores. */
export interface BudgetUse {
  tokens_percent?: number | null;
  cost_percent?: number | null;
  budget_spent?: boolean;
}

const pct = (p: number | null | undefined) => (p == null ? "" : ` (${p}%)`);

/** The team's token and cost budgets against what was measured: tokens are measured, cost is an estimate. */
export function budgetLines(limits: Record<string, unknown>, t: UsageTotals, use: BudgetUse = {}): BudgetLine[] {
  const out: BudgetLine[] = [];
  const maxTokens = typeof limits.max_tokens === "number" ? limits.max_tokens : null;
  const maxCost = typeof limits.max_cost_usd === "number" ? limits.max_cost_usd : null;
  if (maxTokens !== null && (ended(t) === 0 || t.turns_without_tokens >= ended(t))) {
    out.push({
      label: `Token budget ${maxTokens.toLocaleString()}: ${ended(t) === 0 ? "nothing measured yet" : "no turn reported token counts"}`,
      lowerBound: ended(t) > 0,
    });
  } else if (maxTokens !== null) {
    const left = Math.max(0, maxTokens - t.total_tokens);
    const lowerBound = t.turns_without_tokens > 0;
    out.push({
      label: `Token budget ${maxTokens.toLocaleString()}: ${lowerBound ? "at least " : ""}${t.total_tokens.toLocaleString()} measured${pct(use.tokens_percent)}, ${lowerBound ? "at most " : ""}${left.toLocaleString()} left`,
      lowerBound,
    });
  } else {
    out.push({ label: "No token budget", lowerBound: false });
  }
  if (maxCost !== null && t.estimated_cost_usd == null) {
    out.push({
      label: `Cost budget $${maxCost.toFixed(2)}, estimated at API prices: no turn reported an estimate yet (Codex and Gemini report none), so the token budget applies`,
      lowerBound: ended(t) > 0,
    });
  } else if (maxCost !== null) {
    const used = t.estimated_cost_usd ?? 0;
    const lowerBound = t.turns_without_cost > 0;
    out.push({
      label: `Cost budget $${maxCost.toFixed(2)}: ${lowerBound ? "at least " : ""}$${used.toFixed(2)} estimated at API prices${pct(use.cost_percent)}, ${lowerBound ? "at most " : ""}$${Math.max(0, maxCost - used).toFixed(2)} left${lowerBound ? ` (${t.turns_without_cost} ${t.turns_without_cost === 1 ? "turn has" : "turns have"} no estimate)` : ""}`,
      lowerBound,
    });
  }
  return out;
}

/** The share at which Core warns the lead and the user (ADR 0057). */
export const BUDGET_WARN_PERCENT = 80;

/** Whether the budget needs the user's attention, from Core's own figures only. */
export function budgetState(use: BudgetUse): "spent" | "warning" | "ok" {
  if (use.budget_spent) return "spent";
  const highest = Math.max(use.tokens_percent ?? 0, use.cost_percent ?? 0);
  return highest >= BUDGET_WARN_PERCENT ? "warning" : "ok";
}

/**
 * The raise the user typed: only what changed is sent, and Core decides
 * whether it is allowed. Returns an error text for input that is not a number.
 */
export function raiseChange(
  tokensText: string,
  costText: string,
  limits: Record<string, unknown>,
): { change: { max_tokens?: number; max_cost_usd?: number } } | { error: string } {
  const change: { max_tokens?: number; max_cost_usd?: number } = {};
  const tokens = tokensText.replace(/[\s,_]/g, "");
  const cost = costText.replace(/[\s$]/g, "");
  if (tokens !== "") {
    if (!/^\d+$/.test(tokens)) return { error: "Enter the token budget as a whole number." };
    const n = Number(tokens);
    if (n !== limits.max_tokens) change.max_tokens = n;
  }
  if (cost !== "") {
    const n = Number(cost);
    if (!/^\d+(\.\d{1,2})?$/.test(cost) || !Number.isFinite(n)) return { error: "Enter the cost budget in dollars, like 40 or 37.50." };
    if (n !== limits.max_cost_usd) change.max_cost_usd = n;
  }
  if (change.max_tokens === undefined && change.max_cost_usd === undefined) return { error: "Change the token or the cost budget first." };
  return { change };
}
