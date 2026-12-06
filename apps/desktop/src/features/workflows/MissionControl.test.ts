// Mission Control's components rendered to markup (S6): the states a user can
// see — loading, empty, stale, sending, answered, refused — without a DOM.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { ActionState } from "./action";
import { ActionPanel, type Control, MemberTable, MissionControl, Strip } from "./MissionControl";
import { memberRows } from "./mission";
import { NOW, org, task } from "./mission.fixture";

const html = (el: Parameters<typeof renderToStaticMarkup>[0]) => renderToStaticMarkup(el);

function panel(action: ActionState, t = task("greet", { actions: [{ kind: "retry" }] })) {
  const control: Control = { o: org(), action, dispatch: () => {}, send: async () => {}, disabled: action.phase === "sending" };
  return html(createElement(ActionPanel, { task: t, control }));
}

const retry = { kind: "retry" as const, task: "greet", where: "table" as const };

describe("Mission Control components (S6)", () => {
  it("renders the strip without a percentage", () => {
    const s = html(createElement(Strip, { o: org(), now: NOW }));
    expect(s).toContain("Greet in Estonian");
    expect(s).toContain("1 of 3 accepted");
    expect(s).not.toContain("%");
    expect(s).toContain("1 need someone");
  });

  it("renders a team with no subtasks yet as such", () => {
    const o = org({ tasks: org().tasks.slice(0, 1) });
    expect(html(createElement(Strip, { o, now: NOW }))).toContain("none yet");
  });

  it("confirms with what happens, and a reason field", () => {
    const s = panel({ phase: "confirming", target: retry, to: "", reason: "" });
    expect(s).toContain("Run “Task greet” once more?");
    expect(s).toContain("Retry now");
    expect(s).toContain("Reason (optional");
    expect(s).not.toContain("disabled");
  });

  it("disables a confirmation that went stale, with Core's reason", () => {
    const t = task("greet", { actions: [{ kind: "retry", refused: "“Task greet” is being worked on" }] });
    const s = panel({ phase: "confirming", target: retry, to: "", reason: "" }, t);
    expect(s).toContain("This changed since you opened it: “Task greet” is being worked on.");
    expect(s).toMatch(/<button[^>]*disabled[^>]*>Retry now/);
  });

  it("asks for a new owner when reassigning", () => {
    const t = task("greet", { actions: [{ kind: "reassign" }], reassign_to: ["backup"] });
    const s = panel({ phase: "confirming", target: { ...retry, kind: "reassign" }, to: "backup", reason: "" }, t);
    expect(s).toContain("New owner");
    expect(s).toContain("Backup implementer");
  });

  it("shows the request on its way, then only Core's answer", () => {
    expect(panel({ phase: "sending", target: retry })).toContain("Asking Switchyard to retry it");
    const done = panel({ phase: "done", target: retry, text: "Carried out", tone: "ok" });
    expect(done).toContain("Carried out");
    expect(done).toContain('role="status"');
    const failed = panel({ phase: "failed", target: retry, message: "retried 2 times, the limit", code: "invalid_state" });
    expect(failed).toContain("Not done: retry");
    expect(failed).toContain("retried 2 times, the limit");
    expect(failed).toContain('role="alert"');
  });

  it("renders the member table and a loading activity stream", () => {
    const o = org();
    o.tasks[1] = { ...o.tasks[1]!, actions: [{ kind: "interrupt" }, { kind: "retry", refused: "being worked on" }] };
    const s = html(createElement(MissionControl, { o, busy: false, onSending: () => {}, onChanged: () => {} }));
    expect(s).toContain("Implementer");
    expect(s).toContain("Running a command");
    expect(s).toContain("cargo test");
    // Only what Core allows is a button in the table.
    expect(s).toMatch(/<button[^>]*>Interrupt<\/button>/);
    expect(s).not.toMatch(/<button[^>]*>Retry<\/button>/);
    expect(s).toContain("Team activity");
    expect(s).toContain("Loading…");
  });

  it("keeps Core's answer visible after the row moved on to another task (seen in the real app)", () => {
    // The implementer's row leads with its running task; the answer is about its other task.
    const o = org();
    const control: Control = {
      o,
      action: { phase: "done", target: { kind: "cancel", task: "docs", where: "table" }, text: "Carried out: cancelled", tone: "ok" },
      dispatch: () => {},
      send: async () => {},
      disabled: false,
    };
    const s = html(createElement(MemberTable, { rows: memberRows(o, NOW), open: null, onOpen: () => {}, now: NOW, control }));
    expect(s).toContain("Carried out: cancelled");
  });

  it("disables every action while another team control waits for Core", () => {
    const o = org();
    o.tasks[1] = { ...o.tasks[1]!, actions: [{ kind: "interrupt" }] };
    const s = html(createElement(MissionControl, { o, busy: true, onSending: () => {}, onChanged: () => {} }));
    expect(s).toMatch(/<button[^>]*disabled[^>]*>Interrupt<\/button>/);
  });
});
