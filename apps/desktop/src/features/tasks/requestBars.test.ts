import { describe, expect, it } from "vitest";

import type { EventEnvelope } from "../../types/protocol";
import { MAX_BARS, addBars, memberOrder, requestBar, slotOf, summarize } from "./requestBars";

const event = (seq: number, session: string, payload: Record<string, unknown>, type = "diagnostic.request") =>
  ({ seq, event_type: type, occurred_at_ms: seq * 1000, session_id: session, payload }) as unknown as EventEnvelope;

const members = new Map([
  ["s-lead", "lead"],
  ["s-eng", "engineer"],
]);
const member = (s: string) => members.get(s);

describe("live requests", () => {
  it("keeps only the task's own request events, with their reported counts", () => {
    const bar = requestBar(event(5, "s-lead", { input_tokens: 26352, output_tokens: 1635, duration_ms: 900 }), member);
    expect(bar).toEqual({
      seq: 5,
      atMs: 5000,
      session: "s-lead",
      member: "lead",
      context: 26352,
      output: 1635,
      durationMs: 900,
    });
    expect(requestBar(event(6, "s-other", { input_tokens: 1 }), member)).toBeNull();
    expect(requestBar(event(7, "s-lead", {}, "agent.message"), member)).toBeNull();
    // A count the provider did not report stays absent, never 0.
    expect(requestBar(event(8, "s-eng", {}), member)?.context).toBeNull();
  });

  it("adds bars in journal order, once each, keeping the newest", () => {
    const b = (seq: number) => requestBar(event(seq, "s-lead", { input_tokens: seq }), member)!;
    let bars = addBars([], [b(3), b(1)]);
    bars = addBars(bars, [b(2), b(3)]);
    expect(bars.map((x) => x.seq)).toEqual([1, 2, 3]);
    bars = addBars(bars, Array.from({ length: MAX_BARS + 5 }, (_, i) => b(10 + i)));
    expect(bars).toHaveLength(MAX_BARS);
    expect(bars[0]?.seq).toBe(15);
  });

  it("gives each member a fixed colour slot", () => {
    const b = (seq: number, s: string) => requestBar(event(seq, s, {}), member)!;
    const order = memberOrder([], [b(1, "s-eng"), b(2, "s-lead")]);
    expect(order).toEqual(["engineer", "lead"]);
    // A later bar of an earlier member does not repaint anyone.
    expect(memberOrder(order, [b(3, "s-lead"), b(4, "s-eng")])).toEqual(["engineer", "lead"]);
    expect(slotOf(order, "lead")).toBe(1);
    expect(slotOf(["a", "b", "c", "d", "e", "f", "g"], "g")).toBeNull();
  });

  it("summarizes without counting a missing figure as 0 silently", () => {
    const s = summarize([
      requestBar(event(1, "s-lead", { input_tokens: 100, output_tokens: 10 }), member)!,
      requestBar(event(2, "s-eng", {}), member)!,
      requestBar(event(3, "s-eng", { input_tokens: 300 }), member)!,
    ]);
    expect(s).toEqual({ members: 2, requests: 3, tokens: 410, unreported: 1, latestContext: 300 });
  });
});
