// Mission Control (S6): what the team panel shows about the mission, its
// members and their activity. Everything here is a view of Core's records
// (`organizations.get`, `events.list`); nothing is decided here. Which
// interventions are possible comes from Core (`OrgTaskInfo.actions`).
import { describeEvent, formatDuration } from "../../lib/format";
import type {
  EventEnvelope,
  InterventionKind,
  OrgContextEntry,
  OrgReportState,
  OrgAgentInfo,
  OrganizationInfo,
  OrgTaskInfo,
  TeamAssessment,
  TeamWorkState,
  UsageTotals,
} from "../../types/protocol";
import { STATUS_LABEL } from "./interventions";

type Tone = "ok" | "warn" | "error" | "accent" | "neutral";

/** How a member's last turn on a task ended (ADR 0052). */
export const REPORT_STATE: Record<Exclude<OrgReportState, "not_started">, string> = {
  working: "Working",
  reported: "Reported",
  incomplete: "Incomplete report",
  waiting: "Waiting for an answer",
  blocked: "Blocked",
  unusable: "Report block could not be used",
  no_report: "Finished without a structured report",
  failed_before_report: "Failed before reporting",
  interrupted: "Interrupted by Switchyard",
  cancelled: "Cancelled",
};


/** The member's situation in the brief's words: who is working, blocked, waiting, stalled or finished. */
export type MemberCategory = "working" | "blocked" | "waiting" | "stalled" | "finished" | "idle";

export const CATEGORY_LABEL: Record<MemberCategory, [string, Tone]> = {
  working: ["Working", "accent"],
  blocked: ["Blocked", "error"],
  waiting: ["Waiting", "warn"],
  stalled: ["Stalled", "error"],
  finished: ["Finished", "ok"],
  idle: ["Idle", "neutral"],
};

const titleOf = (o: OrganizationInfo, key: string): string =>
  o.agents.find((a) => a.key === key)?.title ?? (key === "you" || key === "user" ? "you" : key);
const taskTitleOf = (o: OrganizationInfo, key: string): string => o.tasks.find((t) => t.key === key)?.title ?? key;

export function elapsedText(fromMs: number, toMs: number): string {
  return formatDuration(Math.max(0, toMs - fromMs));
}

// --- mission strip ----------------------------------------------------------

export interface MissionStrip {
  objective: string;
  status: [string, Tone];
  /** Work subtasks (coordination and the objective excluded); never a percentage. */
  accepted: number;
  cancelled: number;
  open: number;
  total: number;
  /** "12 min", or "ran 40 min" once the team ended. */
  elapsed: string;
  /** Measured tokens of every turn, from the usage breakdown; null when there is none. */
  tokens: UsageTotals | null;
  /** Items that need someone, by severity, from Switchyard's assessment. */
  attention: { blocker: number; no_progress: number; warning: number };
  /** Interventions waiting for your decision. */
  awaiting: number;
  /** A supervisor waits for your answer. */
  question: boolean;
}

const ORG_STATUS: Record<OrganizationInfo["status"], [string, Tone]> = {
  running: ["Running", "accent"],
  waiting: ["Waiting for you", "warn"],
  pausing: ["Pausing…", "warn"],
  paused: ["Paused", "neutral"],
  done: ["Finished", "ok"],
  cancelled: ["Stopped", "neutral"],
};

export const workTasks = (o: OrganizationInfo): OrgTaskInfo[] =>
  o.tasks.filter((t) => t.parent !== null && t.work !== "coordination");

export function missionStrip(o: OrganizationInfo, nowMs: number): MissionStrip {
  const work = workTasks(o);
  const root = o.tasks.find((t) => t.parent === null);
  const ended = o.status === "done" || o.status === "cancelled";
  const attention = { blocker: 0, no_progress: 0, warning: 0 };
  for (const a of o.team_status?.attention ?? []) attention[a.severity] += 1;
  return {
    objective: root?.title ?? "The objective",
    status: ORG_STATUS[o.status],
    accepted: work.filter((t) => t.state === "accepted").length,
    cancelled: work.filter((t) => t.state === "cancelled").length,
    open: work.filter((t) => t.state !== "accepted" && t.state !== "cancelled").length,
    total: work.length,
    elapsed: ended
      ? `ran ${elapsedText(o.created_at_ms, o.updated_at_ms)}`
      : elapsedText(o.created_at_ms, nowMs),
    tokens: o.usage.breakdown?.total ?? null,
    attention,
    awaiting: (o.interventions ?? []).filter((i) => i.status === "awaiting_approval").length,
    question: o.question !== null && o.status === "waiting",
  };
}

// --- work state -------------------------------------------------------------

/** One task's work state as a category, a short label and a reason. */
export function workStateView(
  o: OrganizationInfo,
  t: OrgTaskInfo,
  state: TeamWorkState | undefined,
  nowMs: number,
): { category: MemberCategory; label: string; reason: string | null } {
  const names = (keys: string[]) => keys.map((k) => `“${taskTitleOf(o, k)}”`).join(", ");
  const since = (ms: number) => formatDuration(Math.max(0, nowMs - ms));
  if (!state) {
    // An older Core: only the task's own state.
    if (t.state === "accepted") return { category: "finished", label: "Accepted", reason: null };
    if (t.state === "cancelled") return { category: "finished", label: "Cancelled", reason: null };
    if (t.state === "working") return { category: "working", label: "Working", reason: null };
    return { category: "idle", label: t.state, reason: null };
  }
  switch (state.kind) {
    case "not_started":
      return { category: "idle", label: "Not started", reason: null };
    case "waiting_on":
      return { category: "waiting", label: "Waits for earlier work", reason: names(state.tasks) };
    case "dead_end":
      return { category: "blocked", label: "Blocked", reason: `depends on cancelled ${names(state.tasks)}` };
    case "waiting_provider":
      return {
        category: "waiting",
        label: "Waits for its provider",
        reason: state.until_ms ? `${state.provider} until ${new Date(state.until_ms).toLocaleTimeString()}` : state.provider,
      };
    case "proposed":
      return { category: "waiting", label: "Waits for your approval", reason: "proposed outside the agreed plan" };
    case "working":
      return { category: "working", label: "Working", reason: `for ${since(state.since_ms)}` };
    case "running_command":
      return { category: "working", label: "Running a command", reason: `for ${since(state.since_ms)}` };
    case "waiting_approval":
      return { category: "waiting", label: "Waits for a permission answer", reason: `for ${since(state.since_ms)}` };
    case "stalled":
      return { category: "stalled", label: "No activity", reason: `nothing running, no approval pending, for ${since(state.since_ms)}` };
    case "agent_gone":
      return { category: "stalled", label: "Its agent process ended", reason: `${since(state.since_ms)} ago` };
    case "ended": {
      // Retried or reassigned: the ended turn is history, the task waits to run again.
      if (t.state === "ready") return { category: "waiting", label: "Up next", reason: "runs again when the team continues" };
      // The member's own words are a claim: "blocked" is what it says.
      const how = REPORT_STATE[state.report as Exclude<OrgReportState, "not_started">] ?? state.report;
      if (t.report_state === "blocked") return { category: "blocked", label: "Reports a blocker", reason: how };
      if (t.report_state === "waiting") return { category: "waiting", label: "Asks a question", reason: how };
      const proposal = (o.interventions ?? []).find((i) => i.task === t.key && i.status === "awaiting_approval");
      if (proposal) return { category: "waiting", label: "Waits for your decision", reason: `a proposed ${proposal.kind}` };
      return { category: "waiting", label: "Turn ended", reason: how };
    }
    case "coordinating":
      return { category: "working", label: "Coordinating", reason: null };
    case "accepted":
      return { category: "finished", label: "Accepted", reason: null };
    case "cancelled":
      return { category: "finished", label: "Cancelled", reason: null };
  }
}

// --- member table -----------------------------------------------------------

export interface MemberRow {
  agent: OrgAgentInfo;
  /** The task the row is about: the running one, else the most pressing open one, else the latest. */
  task: OrgTaskInfo | null;
  /** All the member's tasks, the row's first. */
  tasks: OrgTaskInfo[];
  category: MemberCategory;
  label: string;
  reason: string | null;
  /** The running command and its age, from Switchyard's records. */
  command: { text: string; age: string } | null;
  lastActivityMs: number | null;
  tokens: UsageTotals | null;
  /** Signals Switchyard found on the row's task (S4). */
  signals: string[];
}

const PRESSING: MemberCategory[] = ["working", "stalled", "blocked", "waiting", "idle", "finished"];

export function signalText(o: OrganizationInfo, s: TeamAssessment["tasks"][number]["signals"][number]): string {
  switch (s.kind) {
    case "repeating":
      return `The same failing command ran ${s.count} times: ${s.command}`;
    case "failed_turns":
      return `${s.count} failed turns in a row`;
    case "long_command":
      return `A long command: ${s.command}`;
    case "overlap":
      return `Changes the same files as “${taskTitleOf(o, s.task)}”: ${s.paths.join(", ")}`;
  }
}

export function memberRows(o: OrganizationInfo, nowMs: number): MemberRow[] {
  const status = new Map((o.team_status?.tasks ?? []).map((s) => [s.task, s]));
  return o.agents.map((agent): MemberRow => {
    const owned = o.tasks.filter((t) => t.owner === agent.key && t.parent !== null);
    const views = owned.map((t) => ({ t, v: workStateView(o, t, status.get(t.key)?.state, nowMs) }));
    const active = o.activity.kind !== "idle" && o.activity.agent === agent.key;
    const running = active ? views.find((x) => x.t.key === o.activity.task) : undefined;
    const ordered = [...views].sort((a, b) => PRESSING.indexOf(a.v.category) - PRESSING.indexOf(b.v.category));
    const focus = running ?? ordered[0];
    const tokens = o.usage.breakdown?.members.find((m) => m.agent === agent.key)?.totals ?? null;
    const facts = focus ? status.get(focus.t.key) : undefined;
    const command =
      facts?.state.kind === "running_command"
        ? { text: facts.state.command, age: formatDuration(Math.max(0, nowMs - facts.state.since_ms)) }
        : null;
    const base = {
      agent,
      task: focus?.t ?? null,
      tasks: focus ? [focus.t, ...owned.filter((t) => t.key !== focus.t.key)] : owned,
      command,
      lastActivityMs: facts?.last_activity_ms ?? null,
      tokens,
      signals: (facts?.signals ?? []).map((s) => signalText(o, s)),
    };
    // A supervisor checking work is working, whatever its own coordination task says.
    if (active && o.activity.kind === "supervising") {
      const what = o.activity.items.filter((i) => i.startsWith("review ")).map((i) => `“${taskTitleOf(o, i.slice(7))}”`);
      return { ...base, category: "working", label: "Reviewing", reason: what.length ? what.join(", ") : null };
    }
    if (!focus) {
      const ended = agent.status === "done" || o.status === "done" || o.status === "cancelled";
      if (ended) return { ...base, category: "finished", label: "Done", reason: null };
      // A supervisor's work is its members' (the lead owns only the objective, not a row of its own).
      if (agent.kind === "supervisor") {
        return o.question_from === agent.key
          ? { ...base, category: "waiting", label: "Asks you", reason: o.question }
          : { ...base, category: "idle", label: "Supervising", reason: "checks its members' reports" };
      }
      return { ...base, category: "idle", label: "No work assigned", reason: null };
    }
    return { ...base, ...focus.v };
  });
}

// --- actions ----------------------------------------------------------------

export interface ActionView {
  kind: InterventionKind;
  label: string;
  /** Core's reason it would not be carried out now; the control is then disabled with it. */
  refused: string | null;
  /** What happens, shown in the confirmation before anything is sent. */
  confirm: string;
}

const ACTION_LABEL: Record<InterventionKind, string> = {
  interrupt: "Interrupt",
  retry: "Retry",
  cancel: "Cancel",
  reassign: "Reassign",
};

/** The interventions on `t`, as Core offers them (`OrgTaskInfo.actions`); none from an older Core. */
export function actionViews(o: OrganizationInfo, t: OrgTaskInfo): ActionView[] {
  return (t.actions ?? []).map((a) => ({
    kind: a.kind,
    label: ACTION_LABEL[a.kind],
    refused: a.refused ?? null,
    confirm: confirmText(o, t, a.kind),
  }));
}

export function confirmText(o: OrganizationInfo, t: OrgTaskInfo, kind: InterventionKind): string {
  const title = `“${t.title}”`;
  switch (kind) {
    case "interrupt":
      return `Interrupt the turn on ${title}? It stops now, including any command it runs. The files it changed stay in the workspace and its session is kept; ${titleOf(o, supervisorOf(o, t))} reviews the interrupted work and decides what follows. Nothing is cancelled.`;
    case "retry":
      return `Run ${title} once more? Its turn and correction limits are lifted once, under the same policies. Retries so far: ${t.retries ?? 0}; Core allows only a few per task. Its pending review, if any, is replaced by your decision.`;
    case "cancel":
      return `Cancel ${title} and the open work under it? Their tasks are cancelled; the files in the workspace stay and nothing is deleted. ${titleOf(o, supervisorOf(o, t))} is told.`;
    case "reassign":
      return `Give ${title} to another specialist? Its history stays; the new owner starts with fresh turn counters.`;
  }
}

function supervisorOf(o: OrganizationInfo, t: OrgTaskInfo): string {
  return o.agents.find((a) => a.key === t.owner)?.reports_to ?? o.agents.find((a) => a.reports_to === null)?.key ?? "the lead";
}

/**
 * What Core's answer to an intervention says happened: the newest record of that kind on that task.
 * Only this text is shown as the result: nothing is reported done before Core says so.
 */
export function outcomeText(o: OrganizationInfo, kind: InterventionKind, task: string, afterId: number): { text: string; tone: Tone } {
  const rec = [...(o.interventions ?? [])].reverse().find((i) => i.kind === kind && i.task === task);
  if (!rec || rec.id <= afterId) {
    return { text: "Core accepted the request; no change was needed (it was already in effect).", tone: "neutral" };
  }
  const [label, tone] = STATUS_LABEL[rec.status];
  return { text: `${label}${rec.outcome ? `: ${rec.outcome}` : ""}`, tone };
}

/** The newest intervention id, to tell Core's new record from older ones. */
export const lastInterventionId = (o: OrganizationInfo): number =>
  (o.interventions ?? []).reduce((m, i) => Math.max(m, i.id), 0);

// --- activity stream --------------------------------------------------------

export type StreamKind = "work" | "supervision" | "intervention" | "observation" | "team";
export type StreamSeverity = "info" | "attention" | "problem";

export const KIND_LABEL: Record<StreamKind, string> = {
  work: "Work",
  supervision: "Supervision",
  intervention: "Interventions",
  observation: "Observations",
  team: "Team",
};
export const SEVERITY_LABEL: Record<StreamSeverity, string> = {
  info: "Information",
  attention: "Needs attention",
  problem: "Problem",
};

export interface StreamItem {
  seq: number;
  atMs: number;
  kind: StreamKind;
  severity: StreamSeverity;
  /** The member it is about (an agent key), when the event names one. */
  member: string | null;
  /** The team task it is about, when the event names one. */
  task: string | null;
  text: string;
}

const KIND_OF: Record<string, StreamKind> = {
  "organization.task_delegated": "work",
  "organization.work_started": "work",
  "organization.agent_added": "team",
  "organization.supervision_started": "supervision",
  "organization.assessed": "supervision",
  "organization.escalated": "supervision",
  "organization.directive_rejected": "supervision",
  "organization.scope_proposed": "supervision",
  "organization.intervention": "intervention",
  "organization.observed": "observation",
  "organization.goal_checked": "observation",
  "task.stuck_changed": "observation",
  "task.diagnosed": "observation",
  "organization.status_changed": "team",
};

const str = (p: Record<string, unknown>, k: string): string | null => (typeof p[k] === "string" ? (p[k] as string) : null);

function severityOf(e: EventEnvelope): StreamSeverity {
  const p = e.payload;
  switch (e.event_type) {
    case "organization.directive_rejected":
      return "problem";
    case "organization.intervention":
      return str(p, "status") === "failed" ? "problem" : str(p, "status") === "awaiting_approval" ? "attention" : "info";
    case "organization.observed":
      return p["interrupted"] === true ? "attention" : "info";
    case "organization.escalated":
    case "organization.scope_proposed":
      return "attention";
    case "organization.assessed":
      return str(p, "verdict") === "accept" ? "info" : "attention";
    case "organization.goal_checked":
      return ["drifting", "looping"].includes(str(p, "verdict") ?? "") ? "attention" : "info";
    case "task.stuck_changed":
      return str(p, "title") ? "attention" : "info";
    case "task.diagnosed":
      return "attention";
    case "organization.status_changed":
      return str(p, "status") === "waiting" ? "attention" : "info";
    default:
      return "info";
  }
}

/** The member an event names, as an agent key of this team. */
function memberOf(o: OrganizationInfo, e: EventEnvelope, task: string | null): string | null {
  const p = e.payload;
  const named = ["agent", "supervisor", "by", "owner", "key"]
    .map((k) => str(p, k))
    .find((v): v is string => v !== null && o.agents.some((a) => a.key === v));
  if (named) return named;
  if (e.event_type === "organization.intervention" || e.event_type === "organization.observed") {
    return task ? (o.tasks.find((t) => t.key === task)?.owner ?? null) : null;
  }
  return null;
}

const VERDICT: Record<string, string> = {
  accept: "accepted",
  correct: "asked for corrections to",
  reassign: "reassigned",
  cancel: "cancelled",
};

const INTERVENTION_VERB: Record<string, string> = {
  interrupt: "interrupt the turn on",
  retry: "retry",
  cancel: "cancel",
  reassign: "reassign",
};

/** An event in the team's words: member names and task titles, not internal keys. */
export function streamText(o: OrganizationInfo, e: EventEnvelope): string {
  const p = e.payload;
  const who = (k: string) => (k === "user" ? "you" : k === "core" ? "Switchyard" : titleOf(o, k));
  const what = (k: string | null) => (k === null ? "?" : k === "objective" ? "the objective" : `“${taskTitleOf(o, k)}”`);
  const key = str(p, "key");
  switch (e.event_type) {
    case "organization.work_started":
      return `${who(str(p, "agent") ?? "?")} started ${what(key)}`;
    case "organization.supervision_started":
      return `${who(str(p, "supervisor") ?? "?")} is reviewing ${key === "objective" ? "the team's progress" : what(key)}`;
    case "organization.assessed": {
      const v = str(p, "verdict") ?? "?";
      return `${who(str(p, "by") ?? "?")} ${VERDICT[v] ?? v} ${what(key)}`;
    }
    case "organization.agent_added":
      return `${who(str(p, "added_by") ?? "?")} added ${str(p, "title") ?? "a member"}`;
    case "organization.task_delegated":
      return `${who(str(p, "delegated_by") ?? "?")} gave ${what(key)} to ${who(str(p, "owner") ?? "?")}`;
    case "organization.escalated":
      return `${who(str(p, "by") ?? "?")} asks ${str(p, "to") === "user" ? "you" : "its supervisor"}: ${str(p, "question") ?? "?"}`;
    case "organization.observed":
      return `Switchyard noticed on ${what(key)}: ${str(p, "text") ?? "?"}`;
    case "organization.directive_rejected":
      return `${who(str(p, "by") ?? "?")}'s directive was not accepted: ${str(p, "error") ?? "?"}`;
    case "organization.intervention": {
      const status = str(p, "status") ?? "";
      const label = status in STATUS_LABEL ? STATUS_LABEL[status as keyof typeof STATUS_LABEL][0].toLowerCase() : status;
      const outcome = str(p, "outcome");
      return `Intervention to ${INTERVENTION_VERB[str(p, "kind") ?? ""] ?? str(p, "kind")} ${what(key)}: ${label}${outcome ? `. ${outcome}` : ""}`;
    }
    default:
      return describeEvent(e);
  }
}

export function streamItems(o: OrganizationInfo, events: EventEnvelope[]): StreamItem[] {
  return events
    .filter((e) => e.event_type in KIND_OF)
    .map((e): StreamItem => {
      const key = str(e.payload, "key");
      const task = key && o.tasks.some((t) => t.key === key) ? key : null;
      return {
        seq: e.seq,
        atMs: e.occurred_at_ms,
        kind: KIND_OF[e.event_type] ?? "team",
        severity: severityOf(e),
        member: memberOf(o, e, task),
        task,
        text: streamText(o, e),
      };
    })
    .reverse();
}

export interface StreamFilter {
  member: string;
  task: string;
  kind: StreamKind | "";
  severity: StreamSeverity | "";
}

export const NO_FILTER: StreamFilter = { member: "", task: "", kind: "", severity: "" };

/** Severity filters are "at least": "Needs attention" also shows problems. */
export function filterStream(items: StreamItem[], f: StreamFilter): StreamItem[] {
  const rank: Record<StreamSeverity, number> = { info: 0, attention: 1, problem: 2 };
  return items.filter(
    (i) =>
      (f.member === "" || i.member === f.member) &&
      (f.task === "" || i.task === f.task) &&
      (f.kind === "" || i.kind === f.kind) &&
      (f.severity === "" || rank[i.severity] >= rank[f.severity]),
  );
}

// --- agent drawer -----------------------------------------------------------

/** A shared-context entry's status, in the user's words. */
export const CONTEXT_LABEL: Record<OrgContextEntry["status"], string> = {
  verified: "Verified",
  claim: "Claim",
  proposal: "Proposal",
  decided: "Decided",
  superseded: "Replaced",
};

/** The ledger is per session; a resumed session holds several turns: one choice per session. */
export function sessionChoices(
  assignments: { session_id: string | null; step_key: string | null; role: string; started_at_ms: number | null; created_at_ms: number }[],
): { session: string; label: string }[] {
  const by = new Map<string, { turns: string[]; at: number }>();
  for (const a of assignments) {
    if (!a.session_id) continue;
    const e = by.get(a.session_id) ?? { turns: [], at: a.started_at_ms ?? a.created_at_ms };
    e.turns.push(a.step_key?.match(/#(\d+)$/)?.[1] ?? a.role);
    by.set(a.session_id, e);
  }
  return [...by.entries()]
    .map(([session, e]) => ({
      session,
      at: e.at,
      label: `${e.turns.length > 1 ? `Turns ${e.turns.join(", ")}` : turnLabel(`#${e.turns[0] ?? ""}`, e.turns[0] ?? "")}`,
    }))
    .sort((a, b) => b.at - a.at)
    .map(({ session, label }) => ({ session, label }));
}

/** "Turn 2" for a team step key `org:<task>#2`; the role otherwise. */
export function turnLabel(stepKey: string | null, role: string): string {
  const n = stepKey?.match(/#(\d+)$/)?.[1];
  return n ? `Turn ${n}` : role;
}

/** The structured report of a member's latest report message on a task (a claim; Core redacts it). */
export interface ReportView {
  summary: string;
  findings: { title: string; detail: string | null; where: string | null; severity: string | null }[];
  changedFiles: string[];
  blockers: string[];
  openQuestions: string[];
  testsRun: string[];
  atMs: number;
}

const strings = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);

export function latestReport(messages: { payload: Record<string, unknown>; created_at_ms: number; sender: string }[]): ReportView | null {
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (!m || m.sender !== "agent") continue;
    const r = m.payload["report"];
    if (!r || typeof r !== "object") continue;
    const report = r as Record<string, unknown>;
    if (typeof report["summary"] !== "string") continue;
    const findings = Array.isArray(report["findings"]) ? (report["findings"] as Record<string, unknown>[]) : [];
    const testsRun = Array.isArray(report["tests_run"]) ? (report["tests_run"] as Record<string, unknown>[]) : [];
    return {
      summary: report["summary"],
      findings: findings.map((f) => ({
        title: str(f, "title") ?? "(untitled)",
        detail: str(f, "explanation") ?? str(f, "evidence"),
        where: str(f, "path") ? `${str(f, "path")}${typeof f["line"] === "number" ? `:${String(f["line"])}` : ""}` : null,
        severity: str(f, "severity"),
      })),
      changedFiles: strings(report["changed_files"]),
      blockers: strings(report["blockers"]),
      openQuestions: strings(report["open_questions"]),
      testsRun: testsRun.map((t) => [str(t, "command"), str(t, "outcome")].filter(Boolean).join(": ")).filter(Boolean),
      atMs: m.created_at_ms,
    };
  }
  return null;
}
