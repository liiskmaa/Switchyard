import { describe, expect, it } from "vitest";
import type { UsageTotals } from "../../types/protocol";
import { budgetLines, costText, tokensText, turnsText } from "./usage";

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
      label: "Token limit 150: at least 200 used, at most 0 left",
      lowerBound: true,
    });
    expect(budgetLines({}, { ...t, turns_without_tokens: 0 })).toEqual([{ label: "No token limit", lowerBound: false }]);
    expect(budgetLines({ max_cost_usd: 1 }, { ...t, turns_without_tokens: 0, turns_without_cost: 3 })[1]?.label).toBe(
      "Cost limit $1.00 on API-price estimates: no turn reported an estimate, so it cannot be checked",
    );
    expect(budgetLines({ max_tokens: 9 }, { ...t, turns_without_tokens: 3, total_tokens: 0 })[0]?.label).toBe(
      "Token limit 9: no turn reported token counts",
    );
    const cost = budgetLines({ max_cost_usd: 1 }, { ...t, estimated_cost_usd: 0.25, turns_without_cost: 2 })[1];
    expect(cost?.label).toBe(
      "Cost limit $1.00 on API-price estimates: at least $0.25 used, at most $0.75 left (2 turns have no estimate)",
    );
  });
});
