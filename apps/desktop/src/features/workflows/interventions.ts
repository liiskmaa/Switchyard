import type { Intervention, InterventionStatus, OrganizationInfo } from "../../types/protocol";

/** ADR 0055: where an intervention stands, in the user's words. */
export const STATUS_LABEL: Record<InterventionStatus, [string, "ok" | "warn" | "error" | "accent" | "neutral"]> = {
  awaiting_approval: ["Waits for your approval", "warn"],
  approved: ["Approved, being carried out", "accent"],
  executed: ["Carried out", "ok"],
  rejected: ["Declined", "neutral"],
  failed: ["Failed", "error"],
  withdrawn: ["Withdrawn", "neutral"],
};

const VERB: Record<Intervention["kind"], string> = {
  interrupt: "Interrupt the turn on",
  retry: "Retry",
  cancel: "Cancel",
  reassign: "Reassign",
};

const SIGNAL: Record<string, string> = {
  repeating: "a failing command repeated with nothing changed",
  stalled: "no activity, nothing running, no approval pending",
  long_command: "a very long command",
};

/** Who asked for it: an agent's request is only a proposal. */
export function requesterText(o: OrganizationInfo, i: Intervention): string {
  const r = i.requested_by;
  if (r.kind === "user") return "You";
  if (r.kind === "core") return `Switchyard (${SIGNAL[r.signal] ?? r.signal})`;
  return o.agents.find((a) => a.key === r.agent)?.title ?? r.agent;
}

/** "Interrupt the turn on “Write the parser”", "Reassign “X” to Backup". */
export function actionText(o: OrganizationInfo, i: Intervention): string {
  const title = o.tasks.find((t) => t.key === i.task)?.title ?? i.task;
  const to = i.to ? ` to ${o.agents.find((a) => a.key === i.to)?.title ?? i.to}` : "";
  return `${VERB[i.kind]} “${title}”${to}`;
}

/** Proposals first (oldest first), then the rest newest first. */
export function splitInterventions(o: OrganizationInfo): { awaiting: Intervention[]; history: Intervention[] } {
  const all = o.interventions ?? [];
  return {
    awaiting: all.filter((i) => i.status === "awaiting_approval"),
    history: all.filter((i) => i.status !== "awaiting_approval").reverse(),
  };
}
