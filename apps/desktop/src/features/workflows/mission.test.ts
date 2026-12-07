import { describe, expect, it } from "vitest";
import type { EventEnvelope, Intervention, OrgTaskInfo, TeamWorkState } from "../../types/protocol";
import { MIN, NOW, agent, org, task } from "./mission.fixture";
import {
  NO_FILTER,
  actionViews,
  filterStream,
  latestReport,
  memberRows,
  missionStrip,
  outcomeText,
  sessionChoices,
  streamItems,
  turnLabel,
  workStateView,
} from "./mission";

describe("mission strip (S6)", () => {
  it("counts work subtasks without coordination or a percentage", () => {
    const s = missionStrip(org(), NOW);
    expect(s.objective).toBe("Greet in Estonian");
    expect([s.accepted, s.cancelled, s.open, s.total]).toEqual([1, 1, 1, 3]);
    expect(s.elapsed).toBe("30m 0s");
    expect(s.tokens?.total_tokens).toBe(4200);
    expect(s.attention).toEqual({ blocker: 0, no_progress: 1, warning: 1 });
    expect(s.status[0]).toBe("Running");
    expect(s.question).toBe(false);
  });

  it("tells a pause that is still stopping sessions from a finished pause (ADR 0058)", () => {
    // Core reports `pausing` until every halted session has exited.
    expect(missionStrip(org({ status: "pausing", interrupting: 2 }), NOW).status[0]).toBe("Pausing…");
    expect(missionStrip(org({ status: "paused", interrupting: 0 }), NOW).status[0]).toBe("Paused");
    expect(missionStrip(org({ status: "paused" }), NOW).status[0]).toBe("Paused");
  });

  it("counts the lead's question as needing you (seen in the real app: 'nothing' while stuck)", () => {
    expect(missionStrip(org({ status: "waiting", question: "Next?", question_from: "lead" }), NOW).question).toBe(true);
  });

  it("states how long an ended team ran, and has no tokens without a breakdown", () => {
    const o = org({ status: "done" });
    o.usage.breakdown = null;
    const s = missionStrip(o, NOW + 999 * MIN);
    expect(s.elapsed).toBe("ran 25m 0s");
    expect(s.tokens).toBeNull();
  });
});

describe("work state (S6)", () => {
  const o = org();
  const t = task("greet", { state: "reported" });
  const view = (state: TeamWorkState, over: Partial<OrgTaskInfo> = {}) => workStateView(o, { ...t, ...over }, state, NOW);
  it("puts every state in one of the brief's categories", () => {
    expect(view({ kind: "running_command", command: "x", since_ms: NOW - 2 * MIN }).category).toBe("working");
    expect(view({ kind: "stalled", since_ms: NOW - 20 * MIN }).category).toBe("stalled");
    expect(view({ kind: "agent_gone", since_ms: NOW }).category).toBe("stalled");
    expect(view({ kind: "dead_end", tasks: ["old"] })).toMatchObject({ category: "blocked", reason: "depends on cancelled “Task old”" });
    expect(view({ kind: "waiting_on", tasks: ["docs"] }).category).toBe("waiting");
    expect(view({ kind: "waiting_approval", since_ms: NOW }).category).toBe("waiting");
    expect(view({ kind: "waiting_provider", provider: "codex", until_ms: null }).reason).toBe("codex");
    expect(view({ kind: "accepted" }).category).toBe("finished");
    expect(view({ kind: "cancelled" }).category).toBe("finished");
    expect(view({ kind: "not_started" }).category).toBe("idle");
  });
  it("shows a member's own 'blocked' as its claim", () => {
    expect(view({ kind: "ended", report: "Needs a key" }, { report_state: "blocked" })).toEqual({
      category: "blocked",
      label: "Reports a blocker",
      reason: "Needs a key",
    });
    // Retried or reassigned (seen in the real app): the old turn's end is history.
    expect(view({ kind: "ended", report: "reported" }, { state: "ready" })).toMatchObject({ category: "waiting", label: "Up next" });
    // The report state's label, never its code (seen in the real app).
    expect(view({ kind: "ended", report: "reported" })).toMatchObject({ label: "Turn ended", reason: "Reported" });
    const proposed = org({
      interventions: [
        { id: 1, kind: "retry", task: "greet", requested_by: { kind: "supervisor", agent: "lead" }, reason: "", evidence: [],
          consequences: "", status: "awaiting_approval", requested_ms: 0 },
      ],
    });
    expect(workStateView(proposed, t, { kind: "ended", report: "reported" }, NOW)).toEqual({
      category: "waiting",
      label: "Waits for your decision",
      reason: "a proposed retry",
    });
  });
  it("falls back to the task's state from an older Core", () => {
    expect(workStateView(o, { ...t, state: "accepted" }, undefined, NOW).category).toBe("finished");
  });
});

describe("member table (S6)", () => {
  it("shows the running task, its command and age, signals, last activity and tokens", () => {
    const [lead, impl, backup] = memberRows(org(), NOW);
    expect(impl?.task?.key).toBe("greet");
    expect(impl?.label).toBe("Running a command");
    expect(impl?.command).toEqual({ text: "cargo test", age: "3m 0s" });
    expect(impl?.signals[0]).toContain("ran 3 times");
    expect(impl?.lastActivityMs).toBe(NOW - MIN);
    expect(impl?.tokens?.total_tokens).toBe(1500);
    expect(impl?.tasks.map((x) => x.key)).toEqual(["greet", "docs"]);
    // The lead owns only the objective: it supervises, it is not "without work" (seen in the real app).
    expect(lead).toMatchObject({ task: null, category: "idle", label: "Supervising" });
    expect(backup?.category).toBe("finished");
    expect(backup?.tokens).toBeNull();
  });
  it("shows a supervisor checking work as reviewing", () => {
    const rows = memberRows(org({ activity: { kind: "supervising", agent: "lead", task: null, items: ["review greet"] } }), NOW);
    expect(rows[0]).toMatchObject({ category: "working", label: "Reviewing", reason: "“Task greet”" });
  });
  it("shows a lead asking the user as waiting, with its question", () => {
    const rows = memberRows(org({ status: "waiting", question_from: "lead", question: "Next?" }), NOW);
    expect(rows[0]).toMatchObject({ category: "waiting", label: "Asks you", reason: "Next?" });
  });
  it("says when a member has nothing assigned", () => {
    const o = org();
    o.agents.push(agent("idle", "Idle analyst") as never);
    const row = memberRows(o, NOW).find((r) => r.agent.key === "idle");
    expect(row).toMatchObject({ task: null, category: "idle", label: "No work assigned" });
  });
});

describe("actions (S6)", () => {
  it("offers exactly what Core offers, with Core's reasons", () => {
    const o = org();
    const t = task("greet", {
      retries: 1,
      actions: [{ kind: "interrupt" }, { kind: "retry", refused: "“Task greet” is being worked on" }],
    });
    const v = actionViews(o, t);
    expect(v.map((a) => [a.kind, a.refused])).toEqual([
      ["interrupt", null],
      ["retry", "“Task greet” is being worked on"],
    ]);
    expect(v[0]?.confirm).toContain("Engineering lead reviews the interrupted work");
    expect(v[1]?.confirm).toContain("Retries so far: 1");
    // An older Core sends no options: nothing is offered.
    expect(actionViews(o, task("greet"))).toEqual([]);
  });

  it("reports only what Core's answer says happened", () => {
    const rec = (id: number, over: Partial<Intervention>): Intervention => ({
      id,
      kind: "retry",
      task: "greet",
      requested_by: { kind: "user" },
      reason: "",
      evidence: [],
      consequences: "",
      status: "executed",
      requested_ms: 0,
      ...over,
    });
    const o = org({ interventions: [rec(1, {}), rec(2, { kind: "interrupt", status: "approved" })] });
    expect(outcomeText(o, "interrupt", "greet", 1)).toEqual({ text: "Approved, being carried out", tone: "accent" });
    expect(outcomeText(o, "retry", "greet", 0).text).toBe("Carried out");
    // No new record: the request changed nothing (it was already in effect).
    expect(outcomeText(o, "retry", "greet", 2).text).toContain("no change was needed");
    expect(outcomeText(org({ interventions: [rec(3, { status: "failed", outcome: "the turn could not be stopped" })] }), "retry", "greet", 0)).toEqual({
      text: "Failed: the turn could not be stopped",
      tone: "error",
    });
  });
});

const ev = (seq: number, event_type: string, payload: Record<string, unknown>): EventEnvelope => ({
  seq,
  id: `e${seq}`,
  schema_version: 1,
  event_type,
  occurred_at_ms: NOW + seq,
  project_id: null,
  workspace_id: null,
  session_id: null,
  task_id: "t1",
  agent_id: null,
  causation_id: null,
  payload,
});

describe("activity stream (S6)", () => {
  const o = org();
  const items = streamItems(o, [
    ev(1, "organization.task_delegated", { key: "greet", owner: "impl", delegated_by: "lead", title: "Task greet" }),
    ev(2, "organization.work_started", { key: "greet", agent: "impl" }),
    ev(3, "organization.intervention", { key: "greet", kind: "interrupt", status: "awaiting_approval" }),
    ev(4, "organization.directive_rejected", { by: "lead", error: "bad" }),
    ev(5, "organization.assessed", { key: "docs", by: "lead", verdict: "accept" }),
    ev(6, "workflow.started", {}),
  ]);
  it("names member, subtask, kind and severity, newest first, and leaves out other events", () => {
    expect(items.map((i) => i.seq)).toEqual([5, 4, 3, 2, 1]);
    expect(items.find((i) => i.seq === 3)).toMatchObject({ kind: "intervention", severity: "attention", member: "impl", task: "greet" });
    expect(items.find((i) => i.seq === 4)).toMatchObject({ kind: "supervision", severity: "problem", member: "lead", task: null });
    expect(items.find((i) => i.seq === 5)).toMatchObject({ severity: "info", member: "lead", task: "docs" });
  });
  it("words events with names and titles, never internal keys (seen in the real app)", () => {
    const text = (seq: number) => items.find((i) => i.seq === seq)?.text;
    expect(text(1)).toBe("Engineering lead gave “Task greet” to Implementer");
    expect(text(2)).toBe("Implementer started “Task greet”");
    expect(text(3)).toBe("Intervention to interrupt the turn on “Task greet”: waits for your approval");
    expect(text(4)).toBe("Engineering lead's directive was not accepted: bad");
    expect(text(5)).toBe("Engineering lead accepted “Task docs”");
    const added = streamItems(o, [ev(9, "organization.agent_added", { key: "backup", title: "Backup implementer", added_by: "lead" })]);
    expect(added[0]?.text).toBe("Engineering lead added Backup implementer");
  });
  it("filters by member, subtask, kind and at least a severity", () => {
    const seqs = (f: Partial<typeof NO_FILTER>) => filterStream(items, { ...NO_FILTER, ...f }).map((i) => i.seq);
    expect(seqs({})).toHaveLength(5);
    expect(seqs({ member: "impl" })).toEqual([3, 2, 1]);
    expect(seqs({ task: "docs" })).toEqual([5]);
    expect(seqs({ kind: "work" })).toEqual([2, 1]);
    expect(seqs({ severity: "attention" })).toEqual([4, 3]);
    expect(seqs({ severity: "problem" })).toEqual([4]);
    expect(seqs({ member: "impl", severity: "problem" })).toEqual([]);
  });
});

describe("timeline (S6)", () => {
  it("numbers a member's turns instead of showing step keys", () => {
    expect(turnLabel("org:fix#2", "implementer")).toBe("Turn 2");
    expect(turnLabel(null, "implementer")).toBe("implementer");
  });
  it("offers one command-ledger choice per session, naming its turns (a resumed session holds several)", () => {
    const a = (step: string, session: string, at: number) => ({ session_id: session, step_key: step, role: "implementer", started_at_ms: at, created_at_ms: at });
    expect(sessionChoices([a("org:fix#1", "s1", 1), a("org:fix#2", "s1", 2), a("org:fix#3", "s2", 3)])).toEqual([
      { session: "s2", label: "Turn 3" },
      { session: "s1", label: "Turns 1, 2" },
    ]);
    expect(sessionChoices([{ ...a("x", "s1", 1), session_id: null }])).toEqual([]);
  });
});

describe("member report (S6)", () => {
  it("reads the latest agent report, as claims", () => {
    const r = latestReport([
      { sender: "agent", created_at_ms: 1, payload: { report: { summary: "old" } } },
      {
        sender: "agent",
        created_at_ms: 2,
        payload: {
          report: {
            summary: "Two findings",
            findings: [{ title: "Off by one", severity: "high", path: "src/a.rs", line: 3, explanation: "loop" }],
            changed_files: ["src/a.rs"],
            blockers: ["needs a key"],
            open_questions: ["which locale?"],
            tests_run: [{ command: "cargo test", outcome: "failed" }],
          },
        },
      },
      { sender: "operator", created_at_ms: 3, payload: { text: "hi" } },
    ]);
    expect(r).toEqual({
      summary: "Two findings",
      findings: [{ title: "Off by one", detail: "loop", where: "src/a.rs:3", severity: "high" }],
      changedFiles: ["src/a.rs"],
      blockers: ["needs a key"],
      openQuestions: ["which locale?"],
      testsRun: ["cargo test: failed"],
      atMs: 2,
    });
    expect(latestReport([{ sender: "agent", created_at_ms: 1, payload: { text: "no block" } }])).toBeNull();
  });
});
