import { describe, expect, it } from "vitest";
import type { UsageTotals } from "../../types/protocol";
import {
  budgetLines,
  budgetState,
  cacheWriteText,
  costText,
  otherInputTokens,
  raiseChange,
  tokensText,
  turnsText,
} from "./usage";

const base: UsageTotals = {
  turns: 0,
  completed: 0,
  failed: 0,
  interrupted: 0,
  unrecorded: 0,
  running: 0,
  retried: 0,
  turns_without_tokens: 0,
  input_tokens: 0,
  cached_input_tokens: 0,
  output_tokens: 0,
  total_tokens: 0,
  unsuccessful_tokens: 0,
  retried_tokens: 0,
  estimated_cost_usd: null,
  turns_without_cost: 0,
};

describe("usage wording (ADR 0053)", () => {
  it("never shows a missing figure as zero", () => {
    expect(tokensText(base)).toBe("—");
    const codex = { ...base, turns: 1, completed: 1, total_tokens: 120, turns_without_cost: 1 };
    expect(tokensText(codex)).toBe("120");
    expect(costText(codex)).toBe("unavailable");
    const none = { ...base, turns: 2, completed: 1, interrupted: 1, turns_without_tokens: 2, turns_without_cost: 2 };
    expect(tokensText(none)).toBe("unavailable");
  });

  it("marks lower bounds and names failed, interrupted, unrecorded and retried turns", () => {
    const t = {
      ...base,
      turns: 4,
      completed: 2,
      failed: 1,
      unrecorded: 1,
      retried: 1,
      turns_without_tokens: 1,
      total_tokens: 300,
      estimated_cost_usd: 0.5,
      turns_without_cost: 1,
    };
    expect(tokensText(t)).toBe("≥ 300");
    expect(costText(t)).toBe("≥ $0.50");
    expect(turnsText(t)).toBe("4 turns · 1 failed · 1 without a recorded end · 1 retried");
  });

  it("states the budget left, as a bound when turns lack counts", () => {
    const t = { ...base, turns: 3, completed: 2, interrupted: 1, turns_without_tokens: 1, total_tokens: 200 };
    expect(budgetLines({ max_tokens: 150 }, t)[0]).toEqual({
      label: "Token budget 150: at least 200 measured, at most 0 left",
      lowerBound: true,
    });
    expect(budgetLines({}, { ...t, turns_without_tokens: 0 })).toEqual([{ label: "No token budget", lowerBound: false }]);
    expect(budgetLines({ max_cost_usd: 1 }, { ...t, turns_without_tokens: 0, turns_without_cost: 3 })[1]?.label).toBe(
      "Cost budget $1.00, estimated at API prices: no turn reported an estimate yet (Codex and Gemini report none), so the token budget applies",
    );
    expect(budgetLines({ max_tokens: 9 }, { ...t, turns_without_tokens: 3, total_tokens: 0 })[0]?.label).toBe(
      "Token budget 9: no turn reported token counts",
    );
    expect(budgetLines({ max_tokens: 9 }, base)[0]).toEqual({ label: "Token budget 9: nothing measured yet", lowerBound: false });
    const cost = budgetLines({ max_cost_usd: 1 }, { ...t, estimated_cost_usd: 0.25, turns_without_cost: 2 })[1];
    expect(cost?.label).toBe(
      "Cost budget $1.00: at least $0.25 estimated at API prices, at most $0.75 left (2 turns have no estimate)",
    );
  });
});

describe("usage categories (ADR 0058)", () => {
  it("keeps cache writes apart and never invents them for old records", () => {
    const old = { ...base, turns: 1, completed: 1, input_tokens: 100, cached_input_tokens: 60, total_tokens: 120 };
    expect(cacheWriteText(old)).toBe("not reported");
    expect(otherInputTokens(old)).toBe(40);
    const mixed = { ...old, turns: 2, completed: 2, cache_write_tokens: 30, turns_without_cache_write: 1 };
    expect(cacheWriteText(mixed)).toBe("≥ 30");
    expect(otherInputTokens(mixed)).toBe(10);
  });

  it("marks totals with partial turns as lower bounds", () => {
    const t = { ...base, turns: 2, completed: 1, interrupted: 1, total_tokens: 300, turns_partial: 1 };
    expect(tokensText(t)).toBe("≥ 300");
  });
});

describe("budgets (ADR 0057)", () => {
  const t = { ...base, turns: 2, completed: 2, total_tokens: 8_000_000, estimated_cost_usd: 5, turns_without_cost: 1 };

  it("shows Core's percentages, tokens as measured and cost as estimated", () => {
    const lines = budgetLines({ max_tokens: 10_000_000, max_cost_usd: 25 }, t, { tokens_percent: 80, cost_percent: 20 });
    expect(lines.map((l) => l.label)).toEqual([
      "Token budget 10,000,000: 8,000,000 measured (80%), 2,000,000 left",
      "Cost budget $25.00: at least $5.00 estimated at API prices (20%), at most $20.00 left (1 turn has no estimate)",
    ]);
  });

  it("needs attention at 80% and when spent, from Core's figures only", () => {
    expect(budgetState({})).toBe("ok");
    expect(budgetState({ tokens_percent: 79, cost_percent: 10 })).toBe("ok");
    expect(budgetState({ tokens_percent: 10, cost_percent: 80 })).toBe("warning");
    expect(budgetState({ tokens_percent: 100, budget_spent: true })).toBe("spent");
    expect(budgetState({ tokens_percent: 130, budget_spent: false })).toBe("warning");
  });

  it("sends only what the user changed and leaves the rules to Core", () => {
    const limits = { max_tokens: 10_000_000, max_cost_usd: 25 };
    expect(raiseChange("15,000,000", "25", limits)).toEqual({ change: { max_tokens: 15_000_000 } });
    expect(raiseChange("10000000", "$37.50", limits)).toEqual({ change: { max_cost_usd: 37.5 } });
    expect(raiseChange("10000000", "25", limits)).toEqual({ error: "Change the token or the cost budget first." });
    expect(raiseChange("1e9", "25", limits)).toEqual({ error: "Enter the token budget as a whole number." });
    expect(raiseChange("", "abc", limits)).toEqual({ error: "Enter the cost budget in dollars, like 40 or 37.50." });
    // A lower budget is the user's choice too; Core decides whether it is allowed.
    expect(raiseChange("5000", "", limits)).toEqual({ change: { max_tokens: 5_000 } });
  });
});
