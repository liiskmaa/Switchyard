import { coreRequest } from "../../lib/core";
import type { AgentProvider, EventEnvelope, RoleBindings, RoleBindingsPatch } from "../../types/protocol";

export const workflowSettings = (projectId: string) => coreRequest("workflows.settings", { project_id: projectId });
export const saveWorkflowSettings = (projectId: string, bindings: RoleBindings) =>
  coreRequest("workflows.set_settings", { project_id: projectId, bindings });
export const listModels = async (provider: AgentProvider, refresh = false) =>
  (await coreRequest("agents.models", { provider, refresh })).catalog;
export const startWorkflow = (taskId: string, overrides?: RoleBindingsPatch) =>
  coreRequest("workflows.start", overrides ? { task_id: taskId, overrides } : { task_id: taskId });
export const pauseWorkflow = (taskId: string) => coreRequest("workflows.pause", { task_id: taskId });
export const resumeWorkflow = (taskId: string) => coreRequest("workflows.resume", { task_id: taskId });
export const setStepThrough = (taskId: string, on: boolean) => coreRequest("workflows.set_step_through", { task_id: taskId, on });
export const previewNext = (taskId: string) => coreRequest("workflows.preview_next", { task_id: taskId });
export const cancelWorkflow = (taskId: string) => coreRequest("workflows.cancel", { task_id: taskId });
export const requestCorrection = (taskId: string, note?: string) =>
  coreRequest("workflows.request_correction", note ? { task_id: taskId, note } : { task_id: taskId });
export const pendingApprovals = async (sessionId: string) =>
  (await coreRequest("approvals.list", { status: "pending", session_id: sessionId, limit: 20 })).approvals;

export const isWorkflowEvent = (e: EventEnvelope): boolean => e.event_type.startsWith("workflow.");

// --- the task supervisor (ADR 0041) -----------------------------------------------
export const askSupervisor = (taskId: string, text: string) => coreRequest("supervisor.ask", { task_id: taskId, text });
export const getSupervisor = (taskId: string) => coreRequest("supervisor.get", { task_id: taskId });
export const organizationEvents = async (taskId: string) =>
  (await coreRequest("events.list", { task_id: taskId, after_seq: 0, limit: 1000, event_types: ORG_EVENTS })).events;
const ORG_EVENTS = [
  "organization.task_delegated",
  "organization.supervision_started",
  "organization.work_started",
  "organization.assessed",
  "organization.escalated",
  "organization.status_changed",
];
/** Event types of the team's activity stream (S6). */
export const ACTIVITY_EVENTS = [
  ...ORG_EVENTS,
  "organization.agent_added",
  "organization.observed",
  "organization.intervention",
  "organization.goal_checked",
  "organization.scope_proposed",
  "organization.directive_rejected",
  "organization.budget_warning",
  "organization.budget_changed",
  "organization.pause_completed",
  "task.stuck_changed",
  "task.diagnosed",
];
const ACTIVITY_PAGE = 500;
/** Entries kept: older ones are dropped and the stream says so. */
const ACTIVITY_KEEP = 2_000;
/** Pages read per load, so a very long team cannot keep the query busy. */
const ACTIVITY_PAGES = 20;
/**
 * The team's activity, oldest first, read in pages through `events.list` (S6). `complete` is false
 * when older entries were dropped or not read: the newest `ACTIVITY_KEEP` are kept.
 */
export async function organizationActivity(taskId: string): Promise<{ events: EventEnvelope[]; complete: boolean }> {
  let events: EventEnvelope[] = [];
  let dropped = false;
  let after = 0;
  for (let page = 0; page < ACTIVITY_PAGES; page++) {
    const batch = (
      await coreRequest("events.list", { task_id: taskId, after_seq: after, limit: ACTIVITY_PAGE, event_types: ACTIVITY_EVENTS })
    ).events;
    events = events.concat(batch);
    if (events.length > ACTIVITY_KEEP) {
      events = events.slice(-ACTIVITY_KEEP);
      dropped = true;
    }
    const last = batch[batch.length - 1];
    if (batch.length < ACTIVITY_PAGE || !last) return { events, complete: !dropped };
    after = last.seq;
  }
  return { events, complete: false };
}
export const listStuck = async () => (await coreRequest("watchdog.list", {})).items;
export const isStuckEvent = (e: EventEnvelope): boolean => e.event_type === "task.stuck_changed";
export const getDiagnosis = (taskId: string) => coreRequest("diagnosis.get", { task_id: taskId });
export const isDiagnosisEvent = (e: EventEnvelope, taskId: string): boolean =>
  e.event_type === "task.diagnosed" && e.task_id === taskId;
export const isSupervisorEvent = (e: EventEnvelope): boolean => e.event_type.startsWith("supervisor.");

// --- agent organizations (M8.3) ---------------------------------------------------
export const startOrganization = (taskId: string, lead?: { provider: AgentProvider; model: string | null }) =>
  coreRequest(
    "workflows.start",
    lead ? { task_id: taskId, definition: "organization", lead } : { task_id: taskId, definition: "organization" },
  );
export const getOrganization = async (taskId: string) =>
  (await coreRequest("organizations.get", { task_id: taskId })).organization;
export const decideScope = (taskId: string, key: string, approve: boolean) =>
  coreRequest("organizations.decide_scope", { task_id: taskId, key, approve });
export const intervene = (
  taskId: string,
  kind: import("../../types/protocol").InterventionKind,
  key: string,
  extra: { to?: string; reason?: string } = {},
) => coreRequest("organizations.intervene", { task_id: taskId, kind, key, ...extra });
export const decideIntervention = (taskId: string, id: number, approve: boolean) =>
  coreRequest("organizations.decide_intervention", { task_id: taskId, id, approve });
/** The user's explicit budget change (ADR 0057), bound to the revision they saw. */
export const setBudget = (
  taskId: string,
  change: { max_tokens?: number; max_cost_usd?: number },
  expectedRevision: number,
) => coreRequest("organizations.set_budget", { task_id: taskId, ...change, expected_revision: expectedRevision });
export const answerOrganization = (taskId: string, text: string) =>
  coreRequest("organizations.answer", { task_id: taskId, text });
export const instructOrganization = (taskId: string, text: string) =>
  coreRequest("organizations.instruct", { task_id: taskId, text });
export const orgSettings = (projectId: string) => coreRequest("organizations.settings", { project_id: projectId });
export const saveOrgSettings = (
  projectId: string,
  patch: { limits?: Partial<import("../../types/protocol").OrgLimits>; estimates?: import("../../types/protocol").OrgEstimate[] },
) => coreRequest("organizations.set_settings", { project_id: projectId, ...patch });
export const isOrganizationEvent = (e: EventEnvelope): boolean =>
  e.event_type.startsWith("organization.") || e.event_type.startsWith("workflow.") || e.event_type.startsWith("task.");

/** A cancelled or failed task as a new task, by default in the same workspace with its work. */
export const startAgain = (taskId: string, keepWork: boolean) =>
  coreRequest("tasks.start_again", { task_id: taskId, keep_work: keepWork });
