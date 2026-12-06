import { describe, expect, it } from "vitest";
import { type ActionState, IDLE, actionReducer, concerns, isSending } from "./action";

const retry = { kind: "retry" as const, task: "greet", where: "table" as const };
const cancel = { kind: "cancel" as const, task: "docs", where: "drawer" as const };

const run = (...events: Parameters<typeof actionReducer>[1][]): ActionState => events.reduce(actionReducer, IDLE);

describe("intervention control (S6)", () => {
  it("confirms first, then sends once and shows Core's answer", () => {
    const confirming = run({ type: "open", target: retry });
    expect(confirming.phase).toBe("confirming");
    const sending = actionReducer(confirming, { type: "send" });
    expect(isSending(sending)).toBe(true);
    // A second click finds it on its way: nothing new.
    expect(actionReducer(sending, { type: "send" })).toBe(sending);
    expect(actionReducer(sending, { type: "open", target: cancel })).toBe(sending);
    expect(actionReducer(sending, { type: "close" })).toBe(sending);
    expect(actionReducer(sending, { type: "answered", text: "Carried out", tone: "ok" })).toEqual({
      phase: "done",
      target: retry,
      text: "Carried out",
      tone: "ok",
    });
  });

  it("never sends without a confirmation and never shows a result it did not get", () => {
    expect(run({ type: "send" })).toBe(IDLE);
    expect(run({ type: "answered", text: "x", tone: "ok" })).toBe(IDLE);
    expect(run({ type: "open", target: retry }, { type: "answered", text: "x", tone: "ok" }).phase).toBe("confirming");
  });

  it("shows Core's refusal with its code, and can be dismissed", () => {
    const failed = run({ type: "open", target: retry }, { type: "send" }, { type: "refused", message: "being worked on", code: "invalid_state" });
    expect(failed).toEqual({ phase: "failed", target: retry, message: "being worked on", code: "invalid_state" });
    expect(actionReducer(failed, { type: "close" })).toBe(IDLE);
  });

  it("keeps the reassignment target and reason being edited, and closes without sending", () => {
    const s = run(
      { type: "open", target: { ...retry, kind: "reassign" }, to: "backup" },
      { type: "edit", reason: "faster" },
      { type: "edit", to: "other" },
    );
    expect(s).toMatchObject({ phase: "confirming", to: "other", reason: "faster" });
    expect(actionReducer(s, { type: "close" })).toBe(IDLE);
  });

  it("belongs to the place it was asked from", () => {
    const s = run({ type: "open", target: retry });
    expect(concerns(s, "greet", "table")).toBe(true);
    expect(concerns(s, "greet", "drawer")).toBe(false);
    expect(concerns(s, "docs", "table")).toBe(false);
    expect(concerns(IDLE, "greet", "table")).toBe(false);
  });
});
