import { describe, expect, it } from "vitest";
import type { Intervention, OrganizationInfo } from "../../types/protocol";
import { STATUS_LABEL, actionText, requesterText, splitInterventions } from "./interventions";

const o = {
  agents: [{ key: "lead", title: "Engineering lead" }, { key: "backup", title: "Backup implementer" }],
  tasks: [{ key: "greet", title: "Implement the greeting" }],
} as unknown as OrganizationInfo;

const base: Intervention = {
  id: 1,
  kind: "interrupt",
  task: "greet",
  requested_by: { kind: "core", signal: "long_command" },
  reason: "org:greet#1 has run a command for 130 min",
  evidence: [],
  consequences: "stops",
  status: "awaiting_approval",
  requested_ms: 1,
};

describe("interventions (ADR 0055)", () => {
  it("names who asked and what it does", () => {
    expect(requesterText(o, base)).toBe("Switchyard (a very long command)");
    expect(requesterText(o, { ...base, requested_by: { kind: "supervisor", agent: "lead" } })).toBe("Engineering lead");
    expect(requesterText(o, { ...base, requested_by: { kind: "user" } })).toBe("You");
    expect(actionText(o, base)).toBe("Interrupt the turn on “Implement the greeting”");
    expect(actionText(o, { ...base, kind: "reassign", to: "backup" })).toBe(
      "Reassign “Implement the greeting” to Backup implementer",
    );
  });

  it("puts proposals first and labels every status", () => {
    const all = [
      { ...base, id: 1, status: "executed" as const },
      { ...base, id: 2 },
      { ...base, id: 3, status: "failed" as const },
    ];
    const { awaiting, history } = splitInterventions({ ...o, interventions: all });
    expect(awaiting.map((i) => i.id)).toEqual([2]);
    expect(history.map((i) => i.id)).toEqual([3, 1]);
    for (const s of ["awaiting_approval", "approved", "executed", "rejected", "failed", "withdrawn"] as const) {
      expect(STATUS_LABEL[s][0].length).toBeGreaterThan(0);
    }
  });
});
