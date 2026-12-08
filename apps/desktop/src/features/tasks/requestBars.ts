import type { EventEnvelope } from "../../types/protocol";

/** One model request of a running task's agents (`diagnostic.request`, ADR 0061). */
export interface RequestBar {
  seq: number;
  atMs: number;
  session: string;
  /** The member (team) or role (workflow) Core attributes the session to. */
  member: string;
  /** Tokens the request sent: its whole context, cache reads and writes included. Absent: not reported. */
  context: number | null;
  output: number | null;
  durationMs: number | null;
}

/** Bars kept (and drawn); the oldest leave first. */
export const MAX_BARS = 48;

const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);

/** A request event as a bar, if its session belongs to the task (`member` names it). */
export function requestBar(e: EventEnvelope, member: (session: string) => string | undefined): RequestBar | null {
  if (e.event_type !== "diagnostic.request" || !e.session_id) return null;
  const who = member(e.session_id);
  if (who === undefined) return null;
  return {
    seq: e.seq,
    atMs: e.occurred_at_ms,
    session: e.session_id,
    member: who,
    context: num(e.payload.input_tokens),
    output: num(e.payload.output_tokens),
    durationMs: num(e.payload.duration_ms),
  };
}

/** Adds bars (any order, repeats ignored), oldest first, at most [`MAX_BARS`]. */
export function addBars(bars: RequestBar[], more: RequestBar[]): RequestBar[] {
  if (more.length === 0) return bars;
  const seen = new Set(bars.map((b) => b.seq));
  const all = [...bars, ...more.filter((b) => !seen.has(b.seq))];
  all.sort((a, b) => a.seq - b.seq);
  return all.slice(-MAX_BARS);
}

/**
 * Members in a fixed order (first seen keeps its place), so a member's colour
 * never changes while the view is open: colour follows the member, not its rank.
 */
export function memberOrder(previous: string[], bars: RequestBar[]): string[] {
  const order = [...previous];
  for (const b of bars) if (!order.includes(b.member)) order.push(b.member);
  return order;
}

/** Colour slots for members (validated dark categorical palette); past the last, members share "other". */
export const SERIES = 6;

export function slotOf(order: string[], member: string): number | null {
  const i = order.indexOf(member);
  return i >= 0 && i < SERIES ? i : null;
}

export interface LiveSummary {
  /** Members with a request shown. */
  members: number;
  requests: number;
  /** Context plus output of the requests shown; a request without counts adds nothing and is counted apart. */
  tokens: number;
  unreported: number;
  /** The latest request's context. */
  latestContext: number | null;
}

export function summarize(bars: RequestBar[]): LiveSummary {
  let tokens = 0;
  let unreported = 0;
  for (const b of bars) {
    if (b.context === null && b.output === null) unreported++;
    tokens += (b.context ?? 0) + (b.output ?? 0);
  }
  return {
    members: new Set(bars.map((b) => b.member)).size,
    requests: bars.length,
    tokens,
    unreported,
    latestContext: bars.length > 0 ? (bars[bars.length - 1]?.context ?? null) : null,
  };
}
