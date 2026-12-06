// The member table's intervention control (S6): one request at a time,
// confirmed first, and a result only when Core answered. Pure so that the
// duplicate, stale and failure paths are tested.
import type { InterventionKind } from "../../types/protocol";

type Tone = "ok" | "warn" | "error" | "accent" | "neutral";

export interface Target {
  kind: InterventionKind;
  /** The team task's key. */
  task: string;
  /** Where it was asked from: its confirmation and answer are shown there. */
  where: "table" | "drawer";
}

export type ActionState =
  | { phase: "idle" }
  | { phase: "confirming"; target: Target; to: string; reason: string }
  | { phase: "sending"; target: Target }
  | { phase: "done"; target: Target; text: string; tone: Tone }
  | { phase: "failed"; target: Target; message: string; code?: string };

export type ActionEvent =
  | { type: "open"; target: Target; to?: string }
  | { type: "edit"; to?: string; reason?: string }
  | { type: "close" }
  | { type: "send" }
  | { type: "answered"; text: string; tone: Tone }
  | { type: "refused"; message: string; code?: string };

export const IDLE: ActionState = { phase: "idle" };

export function actionReducer(s: ActionState, e: ActionEvent): ActionState {
  switch (e.type) {
    case "open":
      // Nothing new while a request is on its way: one at a time.
      return s.phase === "sending" ? s : { phase: "confirming", target: e.target, to: e.to ?? "", reason: "" };
    case "edit":
      return s.phase === "confirming"
        ? { ...s, to: e.to ?? s.to, reason: e.reason ?? s.reason }
        : s;
    case "close":
      // A request on its way cannot be called back: its answer is still shown.
      return s.phase === "sending" ? s : IDLE;
    case "send":
      // Only a confirmation sends, and only once: a second click finds "sending".
      return s.phase === "confirming" ? { phase: "sending", target: s.target } : s;
    case "answered":
      return s.phase === "sending" ? { phase: "done", target: s.target, text: e.text, tone: e.tone } : s;
    case "refused":
      return s.phase === "sending"
        ? { phase: "failed", target: s.target, message: e.message, ...(e.code ? { code: e.code } : {}) }
        : s;
  }
}

/** True while the control may not start another request. */
export const isSending = (s: ActionState): boolean => s.phase === "sending";

/** The state concerns this task, asked from `where`. */
export const concerns = (s: ActionState, task: string, where: Target["where"]): boolean =>
  s.phase !== "idle" && s.target.task === task && s.target.where === where;
