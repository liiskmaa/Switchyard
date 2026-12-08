import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { coreRequest } from "../../lib/core";
import { formatTokens } from "../../lib/format";
import { useCoreEvents } from "../../stores/core";
import { useCoreQuery } from "../../stores/useCoreQuery";
import type { EventEnvelope } from "../../types/protocol";
import { listSessions } from "../agents/api";
import { getOrganization, isOrganizationEvent } from "../workflows/api";
import { getTask } from "./api";
import { ROLE_LABEL } from "./labels";
import { MAX_BARS, type RequestBar, addBars, memberOrder, requestBar, slotOf, summarize } from "./requestBars";

const BAR = 4;
const GAP = 2;
const HEIGHT = 34;
const WIDTH = MAX_BARS * (BAR + GAP) - GAP;

/**
 * Context sent per model request while a task runs (ADR 0061 `diagnostic.request`):
 * one bar per request, coloured by the member Core attributes its session to.
 * Only Core's records: nothing is shown when the task is not running.
 */
export function LiveRequests({ projectId, rootTaskId }: { projectId: string; rootTaskId: string }) {
  const org = useCoreQuery(`live-org:${rootTaskId}`, () => getOrganization(rootTaskId), {
    refreshOn: (e) => e.task_id === rootTaskId && isOrganizationEvent(e),
  });
  const team = org.data ?? null;
  const detail = useCoreQuery(`live-task:${rootTaskId}`, () => getTask(rootTaskId), {
    enabled: org.data === null && !org.loading,
    refreshOn: (e) => e.task_id === rootTaskId && (e.event_type.startsWith("task.") || e.event_type.startsWith("workflow.")),
  });

  // Session → member: the team's own attribution (ADR 0053), or a workflow's assignments.
  const members = useMemo(() => {
    const m = new Map<string, string>();
    if (team) {
      for (const s of team.usage.breakdown?.sessions ?? []) m.set(s.session_id, s.agent ?? s.role);
    } else {
      for (const a of detail.data?.assignments ?? []) if (a.session_id) m.set(a.session_id, ROLE_LABEL[a.role] ?? a.role);
    }
    return m;
  }, [team, detail.data]);
  const running = team
    ? team.status === "running" || team.status === "pausing"
    : ["running", "pausing"].includes(detail.data?.workflow?.status ?? "");

  const [bars, setBars] = useState<RequestBar[]>([]);
  const [order, setOrder] = useState<string[]>([]);
  const loaded = useRef(new Set<string>());
  // Requests of sessions not attributed yet (a new session starts before Core's
  // attribution is re-read): kept briefly and placed once it is.
  const pending = useRef<EventEnvelope[]>([]);

  useEffect(() => {
    setBars([]);
    setOrder([]);
    loaded.current = new Set();
    pending.current = [];
  }, [rootTaskId]);

  const add = useCallback((more: RequestBar[]) => {
    if (more.length === 0) return;
    setBars((prev) => addBars(prev, more));
    setOrder((prev) => memberOrder(prev, more));
  }, []);

  // The history of the task's live sessions, read once each.
  const live = useCoreQuery(`live-sessions:${projectId}`, () => listSessions({ project_id: projectId, live_only: true }), {
    enabled: running,
    refreshOn: (e) => e.event_type === "agent.started" || e.event_type === "agent.exited",
  });
  useEffect(() => {
    if (!running) return;
    for (const s of live.data ?? []) {
      if (!members.has(s.id) || loaded.current.has(s.id)) continue;
      loaded.current.add(s.id);
      void coreRequest("events.list", { session_id: s.id, event_types: ["diagnostic.request"], after_seq: 0, limit: 1000 })
        .then((r) => add(r.events.flatMap((e) => requestBar(e, (id) => members.get(id)) ?? [])))
        .catch(() => loaded.current.delete(s.id));
    }
    if (pending.current.length > 0) {
      const placed = pending.current.flatMap((e) => requestBar(e, (id) => members.get(id)) ?? []);
      pending.current = pending.current.filter((e) => !members.has(e.session_id ?? ""));
      add(placed);
    }
  }, [running, live.data, members, add]);

  const refreshOrg = org.refresh;
  useCoreEvents(
    useCallback(
      (e: EventEnvelope) => {
        if (e.event_type !== "diagnostic.request" || e.project_id !== projectId || !e.session_id) return;
        const bar = requestBar(e, (id) => members.get(id));
        if (bar) {
          add([bar]);
        } else if (running) {
          pending.current = [...pending.current, e].slice(-200);
          refreshOrg();
        }
      },
      [projectId, members, running, add, refreshOrg],
    ),
  );

  if (!running || bars.length === 0) return null;
  return <RequestsPlot bars={bars} order={order} />;
}

/** The plot itself: bars (oldest left), a hover tooltip, the legend and a summary line. */
export function RequestsPlot({ bars, order }: { bars: RequestBar[]; order: string[] }) {
  const [hover, setHover] = useState<number | null>(null);
  const s = summarize(bars);
  const max = Math.max(1, ...bars.map((b) => b.context ?? 0));
  const shown = bars.slice(-MAX_BARS);
  const offset = MAX_BARS - shown.length;
  const tip = hover !== null ? shown[hover] : undefined;
  const label =
    `${s.members} ${s.members === 1 ? "agent" : "agents"} · last ${s.requests} requests · ` +
    `${formatTokens(s.tokens)} tokens` +
    (s.unreported > 0 ? ` (${s.unreported} without counts)` : "") +
    (s.latestContext !== null ? ` · now ${formatTokens(s.latestContext)} context` : "");
  return (
    <div className="live-requests">
      <div className="live-requests-plot" onMouseLeave={() => setHover(null)}>
        <svg width={WIDTH} height={HEIGHT} role="img" aria-label={`Context sent per model request: ${label}`}>
          <line x1={0} x2={WIDTH} y1={HEIGHT - 0.5} y2={HEIGHT - 0.5} className="live-requests-base" />
          {shown.map((b, i) => {
            const x = (offset + i) * (BAR + GAP);
            const slot = slotOf(order, b.member);
            const h = b.context === null ? 2 : Math.max(2, Math.round((b.context / max) * (HEIGHT - 2)));
            return (
              <g key={b.seq} onMouseEnter={() => setHover(i)}>
                <rect x={x - GAP / 2} y={0} width={BAR + GAP} height={HEIGHT} fill="transparent" />
                <path
                  d={roundedTop(x, HEIGHT - h, BAR, h)}
                  className={b.context === null ? "live-bar-unknown" : `live-bar series-${slot ?? "other"}`}
                  opacity={hover === null || hover === i ? 1 : 0.45}
                />
              </g>
            );
          })}
        </svg>
        {tip ? (
          <div className="live-requests-tip" style={{ left: (offset + (hover ?? 0)) * (BAR + GAP) }}>
            <strong>{tip.member}</strong> · {new Date(tip.atMs).toLocaleTimeString()}
            <br />
            context {tip.context === null ? "not reported" : formatTokens(tip.context)} · output{" "}
            {tip.output === null ? "not reported" : formatTokens(tip.output)}
            {tip.durationMs !== null ? ` · ${(tip.durationMs / 1000).toFixed(1)} s` : ""}
          </div>
        ) : null}
      </div>
      <div className="live-requests-meta">
        <span className="live-requests-legend">
          {order
            .filter((m) => shown.some((b) => b.member === m))
            .map((m) => (
              <span key={m}>
                <i className={`live-swatch series-${slotOf(order, m) ?? "other"}`} aria-hidden="true" />
                {m}
              </span>
            ))}
        </span>
        <span className="muted">{label}</span>
      </div>
    </div>
  );
}

/** A bar with a rounded data end and a square baseline. */
function roundedTop(x: number, y: number, w: number, h: number): string {
  const r = Math.min(2, w / 2, h);
  return `M${x},${y + h}V${y + r}Q${x},${y} ${x + r},${y}H${x + w - r}Q${x + w},${y} ${x + w},${y + r}V${y + h}Z`;
}
