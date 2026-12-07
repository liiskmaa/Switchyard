import { describe, expect, it } from "vitest";

import type { EventEnvelope } from "../types/protocol";
import {
  describeEvent,
  formatClock,
  formatDuration,
  formatRelative,
  formatTimestamp,
  formatWhen,
  mergeEvents,
  turnCostText,
  turnFailureText,
} from "./format";
import { toCoreError } from "./core";

const event = (seq: number, event_type = "project.registered", payload: Record<string, unknown> = {}): EventEnvelope => ({
  seq,
  id: `id-${seq}`,
  schema_version: 1,
  event_type,
  occurred_at_ms: 0,
  project_id: null,
  workspace_id: null,
  session_id: null,
  task_id: null,
  agent_id: null,
  causation_id: null,
  payload,
});

describe("formatting", () => {
  it("formats relative times", () => {
    expect(formatRelative(1000, 2000)).toBe("just now");
    expect(formatRelative(0, 90_000)).toBe("1m ago");
    expect(formatRelative(0, 3 * 3600_000)).toBe("3h ago");
  });

  it("formats durations", () => {
    expect(formatDuration(5_000)).toBe("5s");
    expect(formatDuration(65_000)).toBe("1m 5s");
    expect(formatDuration(90_061_000)).toBe("1d 1h");
  });

  it("describes known and unknown events", () => {
    expect(describeEvent(event(1, "project.registered", { name: "api", root_path: "/r/api" }))).toBe(
      "Registered api at /r/api",
    );
    expect(describeEvent(event(1, "future.event"))).toBe("future.event");
  });
});

describe("mergeEvents", () => {
  it("dedupes by seq, sorts ascending and keeps the newest", () => {
    const merged = mergeEvents([event(1), event(3)], [event(2), event(3), event(4)], 3);
    expect(merged.map((e) => e.seq)).toEqual([2, 3, 4]);
  });
});

describe("toCoreError", () => {
  it("maps bridge command errors", () => {
    const err = toCoreError({ code: "not_found", message: "project x not found" });
    expect(err.code).toBe("not_found");
    expect(err.message).toBe("project x not found");
  });

  it("wraps unknown failures", () => {
    expect(toCoreError("boom").code).toBe("client_error");
  });
});

describe("agent events", () => {
  it("summarises tools and file changes", async () => {
    const { toolSummary } = await import("./format");
    expect(toolSummary("Bash", { command: "cargo test" })).toBe("cargo test");
    expect(toolSummary("Write", { file_path: "/r/a.txt", content: "x" })).toBe("/r/a.txt");
    expect(toolSummary("Unknown", { x: 1 })).toBe("");
    expect(
      describeEvent(event(1, "files.changed", { changes: [{ path: "a", kind: "created" }, { path: "b", kind: "deleted" }] })),
    ).toBe("Files: created a, deleted b");
    expect(describeEvent(event(2, "agent.tool_failed", { tool_name: "Write", rejected: true, output: "no" }))).toBe(
      "Write not run: no",
    );
  });
});

describe("policy events", () => {
  it("say whether a request was decided automatically and why", () => {
    const allowed = event(1, "agent.permission_evaluated", {
      decision: "allow",
      tool_name: "Read",
      target: "/w/README.md",
      explanation: "Built-in default: reading files inside the workspace is allowed.",
    });
    expect(describeEvent(allowed)).toBe(
      "Allowed automatically: Read /w/README.md — Built-in default: reading files inside the workspace is allowed.",
    );
    expect(describeEvent(event(2, "agent.permission_evaluated", { decision: "deny", tool_name: "Teleport", explanation: "x" }))).toBe(
      "Blocked: Teleport — x",
    );
    expect(
      describeEvent(event(3, "agent.permission_resolved", { tool_name: "Bash", status: "denied", source: "policy", note: "No shell" })),
    ).toBe("Bash denied by a policy change: No shell");
    expect(
      describeEvent(
        event(4, "policy.rule_changed", { change: "created", description: "Docs", decision: "allow", category: "file_edit", revision: 1 }),
      ),
    ).toBe("Policy rule created: “Docs” (allow file_edit, revision 1)");
  });
});

describe("cached date formatters", () => {
  it("format exactly like the locale methods they replace", () => {
    for (const ms of [0, 1_794_430_000_000, Date.UTC(2026, 0, 2, 3, 4, 5)]) {
      expect(formatClock(ms)).toBe(new Date(ms).toLocaleTimeString());
      expect(formatTimestamp(ms)).toBe(
        new Date(ms).toLocaleString(undefined, { year: "numeric", month: "short", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" }),
      );
    }
  });
});

describe("turnCostText", () => {
  it("shows the turn's own cost and labels the running total as the session's", () => {
    expect(turnCostText({ turn_cost_usd: 0.00021418, cost_usd: 0.00224667 })).toBe("~$0.0002 this turn · ~$0.0022 session total");
  });
  it("never presents the session total as the turn's cost", () => {
    // Aborted turns and events journaled before turn_cost_usd existed only carry the total.
    expect(turnCostText({ cost_usd: 0.2663024 })).toBe("~$0.2663 session total");
  });
  it("shows nothing when no cost is known", () => {
    expect(turnCostText({ cost_usd: 0 })).toBe("");
    expect(turnCostText({})).toBe("");
  });
});

describe("task events", () => {
  it("describes the task lifecycle", () => {
    expect(describeEvent(event(1, "task.status_changed", { from: "ready", to: "assigned", reason: "implement assigned to codex" }))).toBe(
      "Task ready → assigned (implement assigned to codex)",
    );
    expect(describeEvent(event(2, "task.assigned", { role: "review", provider: "claude_code" }))).toBe(
      "review assigned to Claude Code",
    );
    expect(describeEvent(event(3, "task.assignment_started", { access: "review", context_version: 1, resumed: false }))).toBe(
      "Started a read-only review session with task context v1",
    );
    expect(describeEvent(event(4, "task.message_recorded", { kind: "proposal", sender: "agent", summary: "Split it" }))).toBe(
      "Proposal from agent: Split it",
    );
  });

  it("says when Core overrode a review verdict", () => {
    expect(
      describeEvent(event(5, "task.review_recorded", { result: "blocked", reported_result: "approved", workspace_changed: true, findings: 1 })),
    ).toBe("Review recorded as blocked: the workspace changed during the review (reviewer said approved)");
  });
});

describe("workflow events", () => {
  it("names the stage, provider and model", () => {
    expect(
      describeEvent(
        event(1, "workflow.stage_changed", { stage: "correction", step_key: "implement#2", provider: "codex", model: "gpt-6-luna" }),
      ),
    ).toBe("Workflow: correction (implement#2) by Codex, gpt-6-luna");
    expect(describeEvent(event(2, "workflow.stage_changed", { stage: "review", step_key: "review#1", provider: "claude_code", model: null }))).toBe(
      "Workflow: review (review#1) by Claude Code, CLI default model",
    );
    expect(describeEvent(event(3, "workflow.waiting", { reason: "review#3 still requests changes" }))).toBe(
      "Workflow needs you: review#3 still requests changes",
    );
  });
});

describe("turn failures (ADR 0049)", () => {
  const now = new Date(2026, 10, 30, 12, 0).getTime();
  const at = new Date(2026, 10, 30, 14, 5).getTime();

  it("names the cause and when it resets", () => {
    const p = { success: false, failure: { kind: "usage_limit", retry_at_ms: at, reset_known: true, message: "You've hit your limit" } };
    expect(turnFailureText(p, now)).toBe(`usage limit reached (resets ${formatWhen(at, now)}): You've hit your limit`);
    expect(turnFailureText({ failure: { kind: "auth", reset_known: false, message: "" } }, now)).toBe("not signed in");
    expect(turnFailureText({ success: false, reason: "x" }, now)).toBeNull();
  });

  it("shows the weekday only for another day", () => {
    expect(formatWhen(at, now)).not.toMatch(/Mon|Tue|Wed|Thu|Fri|Sat|Sun/);
    expect(formatWhen(at + 24 * 3600_000, now)).toMatch(/Mon|Tue|Wed|Thu|Fri|Sat|Sun/);
  });

  it("describes a failed turn by its cause", () => {
    const e = event(1, "agent.turn_completed", { success: false, interrupted: false, reason: "completed", failure: { kind: "overloaded", message: "API Error: 529" } });
    expect(describeEvent(e)).toBe("Turn ended with an error (provider overloaded: API Error: 529)");
  });
});

describe("budget events (ADR 0057)", () => {
  it("names the warning and both sides of a change", () => {
    expect(
      describeEvent(
        event(1, "organization.budget_warning", {
          text: "The team has used 88% of its token budget. At 100% it stops until you raise the budget.",
        }),
      ),
    ).toBe("Budget: The team has used 88% of its token budget. At 100% it stops until you raise the budget.");
    expect(
      describeEvent(
        event(2, "organization.budget_changed", {
          before: { max_cost_usd: 25, max_tokens: 250 },
          after: { max_cost_usd: 25, max_tokens: 5000 },
          revision: 1,
          by: "user",
        }),
      ),
    ).toBe("You changed the team's budget from 250 tokens, $25.00 estimated to 5,000 tokens, $25.00 estimated");
  });
});
