// Test data for Mission Control (S6): a running team of a lead and two implementers.
import type { OrganizationInfo, OrgTaskInfo, UsageTotals } from "../../types/protocol";

export const NOW = 10_000_000;
export const MIN = 60_000;

export const totals = (over: Partial<UsageTotals> = {}): UsageTotals => ({
  turns: 2,
  completed: 2,
  failed: 0,
  interrupted: 0,
  unrecorded: 0,
  running: 0,
  retried: 0,
  turns_without_tokens: 0,
  input_tokens: 1000,
  cached_input_tokens: 0,
  output_tokens: 500,
  total_tokens: 1500,
  unsuccessful_tokens: 0,
  retried_tokens: 0,
  estimated_cost_usd: null,
  turns_without_cost: 2,
  ...over,
});

export const task = (key: string, over: Partial<OrgTaskInfo> = {}): OrgTaskInfo => ({
  key,
  task_id: `id-${key}`,
  title: `Task ${key}`,
  description: null,
  work: "implementation",
  parent: "objective",
  owner: "impl",
  scope: [],
  acceptance: [],
  depends_on: [],
  state: "ready",
  corrections: 0,
  summary: null,
  created_by: "lead",
  report_state: "not_started",
  ...over,
});

export const agent = (key: string, title: string, over: Record<string, unknown> = {}) => ({
  id: `a-${key}`,
  key,
  title,
  kind: "specialist",
  reports_to: "lead",
  responsibility: "",
  scope: [],
  capabilities: [],
  provider: "claude_code",
  model: null,
  selection: "",
  status: "idle",
  created_by: "lead",
  depth: 1,
  ...over,
});

export function org(over: Partial<OrganizationInfo> = {}): OrganizationInfo {
  return {
    task_id: "t1",
    workspace_id: "w1",
    status: "running",
    reason: null,
    agents: [
      agent("lead", "Engineering lead", { kind: "supervisor", reports_to: null, depth: 0 }),
      agent("impl", "Implementer"),
      agent("backup", "Backup implementer"),
    ],
    tasks: [
      task("objective", { title: "Greet in Estonian", parent: null, work: "coordination", owner: "lead", state: "delegated" }),
      task("greet", { state: "working", report_state: "working" }),
      task("docs", { state: "accepted" }),
      task("old", { state: "cancelled", owner: "backup" }),
    ],
    activity: { kind: "working", agent: "impl", task: "greet", items: [] },
    queued_checkpoints: 0,
    limits: {},
    usage: {
      supervision_turns: 1,
      max_supervision_turns: 10,
      agents: 3,
      max_agents: 5,
      tasks: 4,
      max_tasks: 10,
      cost_usd: 0,
      tokens: 0,
      breakdown: {
        total: totals({ total_tokens: 4200 }),
        members: [{ agent: "impl", roles: ["implementer"], provider: "claude_code", model: null, tasks: ["greet"], sessions: 1, totals: totals() }],
        models: [],
        sessions: [],
      },
    },
    question: null,
    question_from: null,
    context: [],
    final_summary: null,
    team_status: {
      at_ms: NOW,
      attention: [
        { severity: "no_progress", basis: "fact", task: "greet", text: "The same failing command ran 3 times" },
        { severity: "warning", basis: "inference", text: "Overlapping files" },
      ],
      tasks: [
        {
          task: "greet",
          owner: "impl",
          state: { kind: "running_command", command: "cargo test", since_ms: NOW - 3 * MIN },
          signals: [{ kind: "repeating", command: "cargo test", count: 3, exit_codes: [1, 1, 1], first_ms: 0, last_ms: 1 }],
          last_activity_ms: NOW - MIN,
          commands: 5,
          failed_commands: 3,
        },
      ],
    },
    interventions: [],
    created_at_ms: NOW - 30 * MIN,
    updated_at_ms: NOW - 5 * MIN,
    ...over,
  } as OrganizationInfo;
}

