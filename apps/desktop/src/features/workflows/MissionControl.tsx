import { Fragment, type KeyboardEvent, type ReactNode, useCallback, useEffect, useReducer, useRef, useState } from "react";

import { Badge, Button, ErrorNotice } from "../../components/ui";
import { providerName } from "../../lib/agents";
import { toCoreError } from "../../lib/core";
import { formatClock, formatTimestamp, formatWhen, shortId } from "../../lib/format";
import { useNow } from "../../lib/useNow";
import { useCoreQuery } from "../../stores/useCoreQuery";
import type { EventEnvelope, OrganizationInfo, OrgTaskInfo, TaskDetail } from "../../types/protocol";
import { CommandLedger } from "../agents/CommandLedger";
import { getTask } from "../tasks/api";
import { type ActionState, IDLE, actionReducer, concerns, isSending } from "./action";
import { intervene, isOrganizationEvent, organizationActivity } from "./api";
import { STATUS_LABEL, actionText, requesterText } from "./interventions";
import {
  type ActionView,
  CATEGORY_LABEL,
  CONTEXT_LABEL,
  KIND_LABEL,
  type MemberRow,
  NO_FILTER,
  SEVERITY_LABEL,
  type StreamFilter,
  type StreamKind,
  type StreamSeverity,
  actionViews,
  filterStream,
  lastInterventionId,
  latestReport,
  memberRows,
  missionStrip,
  outcomeText,
  sessionChoices,
  streamItems,
  turnLabel,
  workStateView,
} from "./mission";
import { costText, tokensText, turnsText } from "./usage";

const SEVERITY_TONE: Record<StreamSeverity, "neutral" | "warn" | "error"> = {
  info: "neutral",
  attention: "warn",
  problem: "error",
};

/**
 * Mission Control (S6): the mission at a glance, each member's situation with the
 * interventions Core allows on its work, a member's full record, and the team's
 * activity. A view of Core's records; every action is decided and confirmed by Core.
 */
export function MissionControl({
  o,
  busy,
  onSending,
  onChanged,
}: {
  o: OrganizationInfo;
  /** Another team control is waiting for Core. */
  busy: boolean;
  onSending: (sending: boolean) => void;
  onChanged: () => void;
}) {
  const now = useNow(5_000);
  const [action, dispatch] = useReducer(actionReducer, IDLE);
  const inFlight = useRef(false);
  const [open, setOpen] = useState<string | null>(null);
  const rows = memberRows(o, now);
  const drawer = rows.find((r) => r.agent.key === open) ?? null;

  const send = async (s: ActionState) => {
    if (s.phase !== "confirming" || inFlight.current) return;
    inFlight.current = true;
    const { target, to, reason } = s;
    const before = lastInterventionId(o);
    dispatch({ type: "send" });
    onSending(true);
    try {
      const extra: { to?: string; reason?: string } = {};
      if (target.kind === "reassign") extra.to = to;
      if (reason.trim()) extra.reason = reason.trim();
      const r = await intervene(o.task_id, target.kind, target.task, extra);
      const outcome = r.organization
        ? outcomeText(r.organization, target.kind, target.task, before)
        : { text: "Core accepted the request.", tone: "neutral" as const };
      dispatch({ type: "answered", ...outcome });
      onChanged();
    } catch (e) {
      const err = toCoreError(e);
      dispatch({ type: "refused", message: err.message, code: err.code });
    } finally {
      inFlight.current = false;
      onSending(false);
    }
  };

  const control = { o, action, dispatch, send, disabled: busy || isSending(action) };
  return (
    <section className="mission" aria-label="Mission control">
      <Strip o={o} now={now} />
      <MemberTable rows={rows} open={open} onOpen={setOpen} now={now} control={control} />
      {drawer ? <AgentDrawer row={drawer} now={now} control={control} onClose={() => setOpen(null)} /> : null}
      <ActivityStream o={o} />
    </section>
  );
}

export interface Control {
  o: OrganizationInfo;
  action: ActionState;
  dispatch: (e: Parameters<typeof actionReducer>[1]) => void;
  send: (s: ActionState) => Promise<void>;
  /** No new request while one is on its way (here or elsewhere in the panel). */
  disabled: boolean;
}

// --- mission strip ----------------------------------------------------------

export function Strip({ o, now }: { o: OrganizationInfo; now: number }) {
  const s = missionStrip(o, now);
  const need = s.attention.blocker + s.attention.no_progress;
  return (
    <dl className="mission-strip">
      <div className="mission-objective">
        <dt>Objective</dt>
        <dd title={s.objective}>{s.objective}</dd>
      </div>
      <div>
        <dt>State</dt>
        <dd>
          <Badge tone={s.status[1]}>{s.status[0]}</Badge>
        </dd>
      </div>
      <div>
        <dt>Subtasks</dt>
        <dd>
          {s.total === 0 ? (
            <span className="muted">none yet</span>
          ) : (
            <>
              {s.accepted} of {s.total} accepted
              {s.cancelled ? <span className="muted"> · {s.cancelled} cancelled</span> : null}
              {s.open ? <span className="muted"> · {s.open} open</span> : null}
            </>
          )}
        </dd>
      </div>
      <div>
        <dt>Elapsed</dt>
        <dd>{s.elapsed}</dd>
      </div>
      <div>
        <dt>Tokens</dt>
        <dd title={s.tokens ? turnsText(s.tokens) : undefined}>{s.tokens ? tokensText(s.tokens) : "—"}</dd>
      </div>
      <div>
        <dt>Attention</dt>
        <dd>
          {need === 0 && s.attention.warning === 0 && s.awaiting === 0 && !s.question ? (
            <span className="muted">nothing</span>
          ) : (
            <>
              {need ? <Badge tone="error">{need} need someone</Badge> : null}{" "}
              {s.attention.warning ? <Badge tone="warn">{s.attention.warning} warnings</Badge> : null}{" "}
              {s.awaiting ? <Badge tone="warn">{s.awaiting} for your approval</Badge> : null}{" "}
              {s.question ? <Badge tone="warn">a question for you</Badge> : null}
            </>
          )}
        </dd>
      </div>
    </dl>
  );
}

// --- member table -----------------------------------------------------------

export function MemberTable({
  rows,
  open,
  onOpen,
  now,
  control,
}: {
  rows: MemberRow[];
  open: string | null;
  onOpen: (key: string | null) => void;
  now: number;
  control: Control;
}) {
  if (rows.length === 0) return <p className="muted small">The team has no members yet: the lead plans first.</p>;
  return (
    <table className="mission-table">
      <caption className="sr-only">Team members, their work and what you can do about it</caption>
      <thead>
        <tr>
          <th scope="col">Member</th>
          <th scope="col">Assigned to</th>
          <th scope="col">Status</th>
          <th scope="col">Running</th>
          <th scope="col">Last activity</th>
          <th scope="col">Tokens</th>
          <th scope="col">
            <span className="sr-only">Actions</span>
          </th>
        </tr>
      </thead>
      <tbody>
        {rows.map((r) => {
          const [, tone] = CATEGORY_LABEL[r.category];
          const actions = r.task ? actionViews(control.o, r.task).filter((a) => !a.refused) : [];
          // The answer stays with the member holding the task it is about, even when the row now
          // leads with another task (a cancel or reassign changes that).
          const subject = r.tasks.find((t) => concerns(control.action, t.key, "table"));
          return (
            <Fragment key={r.agent.key}>
              <MemberRowView r={r} open={open === r.agent.key} onOpen={onOpen} now={now} tone={tone}>
                {r.task ? <ActionButtons task={r.task} actions={actions} control={control} where="table" /> : null}
              </MemberRowView>
              {subject ? (
                <tr className="mission-row-action">
                  <td colSpan={7}>
                    <ActionPanel task={subject} control={control} />
                  </td>
                </tr>
              ) : null}
            </Fragment>
          );
        })}
      </tbody>
    </table>
  );
}

function MemberRowView({
  r,
  open,
  onOpen,
  now,
  tone,
  children,
}: {
  r: MemberRow;
  open: boolean;
  onOpen: (key: string | null) => void;
  now: number;
  tone: "ok" | "warn" | "error" | "accent" | "neutral";
  children: ReactNode;
}) {
  const more = r.tasks.length - 1;
  return (
    <tr className={`mission-row ${r.category}${open ? " open" : ""}`}>
        <th scope="row">
          <button
            type="button"
            className="link mission-member"
            aria-expanded={open}
            aria-controls={`mission-drawer-${r.agent.key}`}
            onClick={() => onOpen(open ? null : r.agent.key)}
          >
            {r.agent.title}
          </button>
          <span className="muted small mission-sub">
            {providerName(r.agent.provider)}
            {r.agent.model ? ` · ${r.agent.model}` : ""}
            {r.agent.kind === "supervisor" ? " · supervisor" : ""}
          </span>
        </th>
        <td>
          {r.task ? r.task.title : <span className="muted">—</span>}
          {more > 0 ? <span className="muted small"> +{more} more</span> : null}
        </td>
        <td>
          <Badge tone={tone}>{r.label}</Badge>
          {r.reason ? <span className="muted small mission-reason"> {r.reason}</span> : null}
          {r.signals.length ? (
            <ul className="mission-signals small">
              {r.signals.map((s) => (
                <li key={s}>{s}</li>
              ))}
            </ul>
          ) : null}
        </td>
        <td>
          {r.command ? (
            <>
              <code className="mission-command" title={r.command.text}>
                {r.command.text}
              </code>
              <span className="muted small"> {r.command.age}</span>
            </>
          ) : (
            <span className="muted">—</span>
          )}
        </td>
        <td className="small">
          {r.lastActivityMs ? (
            <time title={formatTimestamp(r.lastActivityMs)}>{formatWhen(r.lastActivityMs, now)}</time>
          ) : (
            <span className="muted">—</span>
          )}
        </td>
        <td className="small" title={r.tokens ? turnsText(r.tokens) : undefined}>
          {r.tokens ? tokensText(r.tokens) : <span className="muted">—</span>}
        </td>
        <td className="mission-actions">{children}</td>
    </tr>
  );
}

// --- actions ----------------------------------------------------------------

/**
 * The interventions Core offers on a task: each opens a confirmation stating what happens;
 * the result shown is Core's answer. `compact` shows only the available ones.
 */
function ActionButtons({
  task,
  actions,
  control,
  where,
}: {
  task: OrgTaskInfo;
  actions: ActionView[];
  control: Control;
  where: "table" | "drawer";
}) {
  const { action, dispatch, disabled } = control;
  const compact = where === "table";
  const mine = concerns(action, task.key, where);
  if (actions.length === 0 && !mine) return compact ? null : <p className="muted small">No interventions are possible now.</p>;
  return (
    <div className="mission-action-box">
      <span className="org-actions">
        {actions.map((a) =>
          compact || !a.refused ? (
            <Button
              key={a.kind}
              variant="ghost"
              disabled={disabled || !!a.refused || (mine && action.phase === "confirming")}
              {...(a.refused ? { title: a.refused } : {})}
              onClick={() =>
                dispatch({
                  type: "open",
                  target: { kind: a.kind, task: task.key, where },
                  ...(a.kind === "reassign" && task.reassign_to?.[0] ? { to: task.reassign_to[0] } : {}),
                })
              }
            >
              {a.label}
            </Button>
          ) : null,
        )}
      </span>
      {!compact ? (
        <ul className="muted small mission-refused">
          {actions
            .filter((a) => a.refused)
            .map((a) => (
              <li key={a.kind}>
                {a.label}: not now, {a.refused}
              </li>
            ))}
        </ul>
      ) : null}
      {mine && !compact ? <ActionPanel task={task} control={control} /> : null}
    </div>
  );
}

/** The confirmation, the request on its way, and Core's answer, in place. */
export function ActionPanel({ task, control }: { task: OrgTaskInfo; control: Control }) {
  const { o, action, dispatch, send } = control;
  const confirmRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (action.phase === "confirming") confirmRef.current?.focus();
  }, [action.phase]);
  if (action.phase === "idle") return null;
  const view = actionViews(o, task).find((a) => a.kind === action.target.kind);
  const close = () => dispatch({ type: "close" });
  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Escape") close();
  };
  if (action.phase === "confirming") {
    // Stale: the task changed since the confirmation opened and Core would now refuse it.
    const stale = view?.refused ?? (view ? null : "Core no longer offers this");
    const targets = task.reassign_to ?? [];
    return (
      <div
        ref={confirmRef}
        className="mission-confirm"
        role="group"
        aria-label={`Confirm: ${view?.label ?? action.target.kind}`}
        tabIndex={-1}
        onKeyDown={onKey}
      >
        <p className="small">{view?.confirm}</p>
        {action.target.kind === "reassign" && !stale ? (
          <label className="small mission-field">
            New owner{" "}
            <select
              className="input select"
              value={action.to}
              onChange={(e) => dispatch({ type: "edit", to: e.target.value })}
            >
              {targets.map((k) => (
                <option key={k} value={k}>
                  {o.agents.find((a) => a.key === k)?.title ?? k}
                </option>
              ))}
            </select>
          </label>
        ) : null}
        {!stale ? (
          <label className="small mission-field">
            Reason (optional, the team sees it){" "}
            <input
              className="input"
              maxLength={2000}
              value={action.reason}
              onChange={(e) => dispatch({ type: "edit", reason: e.target.value })}
            />
          </label>
        ) : (
          <p className="small mission-stale" role="alert">
            This changed since you opened it: {stale}.
          </p>
        )}
        <span className="org-actions">
          <Button
            variant={action.target.kind === "retry" ? "default" : "danger"}
            disabled={!!stale || control.disabled || (action.target.kind === "reassign" && !action.to)}
            onClick={() => void send(action)}
          >
            {view ? `${view.label} now` : "Confirm"}
          </Button>
          <Button variant="ghost" onClick={close}>
            Keep as is
          </Button>
        </span>
      </div>
    );
  }
  if (action.phase === "sending") {
    return (
      <p className="small muted mission-result" role="status" aria-live="polite">
        Asking Switchyard to {action.target.kind} it…
      </p>
    );
  }
  if (action.phase === "done") {
    return (
      <p className="small mission-result" role="status" aria-live="polite">
        <Badge tone={action.tone}>Switchyard</Badge> {action.text}{" "}
        <button type="button" className="link small" onClick={close}>
          Dismiss
        </button>
      </p>
    );
  }
  return (
    <div className="mission-result" role="alert">
      <ErrorNotice title={`Not done: ${action.target.kind}`} message={action.message} {...(action.code ? { code: action.code } : {})} />
      <button type="button" className="link small" onClick={close}>
        Dismiss
      </button>
    </div>
  );
}

// --- agent drawer -----------------------------------------------------------

function AgentDrawer({ row, now, control, onClose }: { row: MemberRow; now: number; control: Control; onClose: () => void }) {
  const [selected, setSelected] = useState<string | null>(row.task?.key ?? null);
  const task = row.tasks.find((t) => t.key === selected) ?? row.task;
  const headingRef = useRef<HTMLHeadingElement>(null);
  useEffect(() => headingRef.current?.focus(), [row.agent.key]);
  return (
    <aside
      id={`mission-drawer-${row.agent.key}`}
      className="mission-drawer"
      aria-labelledby={`mission-drawer-title-${row.agent.key}`}
      onKeyDown={(e) => {
        if (e.key === "Escape" && control.action.phase !== "confirming") onClose();
      }}
    >
      <header className="mission-drawer-head">
        <h3 id={`mission-drawer-title-${row.agent.key}`} ref={headingRef} tabIndex={-1} className="policy-section">
          {row.agent.title}
        </h3>
        <span className="muted small">
          {providerName(row.agent.provider)} · {row.agent.model ?? "CLI default model"} · {row.agent.responsibility}
        </span>
        <Button variant="ghost" onClick={onClose}>
          Close
        </Button>
      </header>
      {row.tasks.length > 1 ? (
        <div className="mission-tabs" role="group" aria-label="The member's subtasks">
          {row.tasks.map((t) => (
            <button
              key={t.key}
              type="button"
              className={`mission-tab${t.key === task?.key ? " current" : ""}`}
              aria-pressed={t.key === task?.key}
              onClick={() => setSelected(t.key)}
            >
              {t.title}
            </button>
          ))}
        </div>
      ) : null}
      {task ? <TaskRecord key={task.key} task={task} now={now} control={control} /> : <p className="muted small">No work assigned.</p>}
    </aside>
  );
}

function TaskRecord({ task, now, control }: { task: OrgTaskInfo; now: number; control: Control }) {
  const { o } = control;
  const facts = o.team_status?.tasks.find((s) => s.task === task.key);
  const view = workStateView(o, task, facts?.state, now);
  const detail = useCoreQuery<TaskDetail | null>(
    `mission-task:${task.task_id ?? task.key}`,
    () => (task.task_id ? getTask(task.task_id) : Promise.resolve(null)),
    { refreshOn: isOrganizationEvent },
  );
  const d = detail.data;
  const report = d ? latestReport(d.messages) : null;
  const attention = (o.team_status?.attention ?? []).filter((a) => a.task === task.key);
  const notes = o.context.filter(
    (e) => e.task === task.key && e.status !== "superseded" && ["finding", "risk", "observation", "decision", "escalation"].includes(e.kind),
  );
  const interventions = (o.interventions ?? []).filter((i) => i.task === task.key);
  const sessions = sessionChoices(d?.assignments ?? []);
  const [session, setSession] = useState<string | null>(null);
  const shownSession = session ?? sessions[0]?.session ?? null;
  const usage = (o.usage.breakdown?.sessions ?? []).filter((s) => s.task === task.key);
  return (
    <div className="mission-record">
      <p className="small">
        <Badge tone={CATEGORY_LABEL[view.category][1]}>{view.label}</Badge>
        {view.reason ? <span className="muted"> {view.reason}</span> : null}
        {facts ? (
          <span className="muted">
            {" "}
            · latest turn: {facts.commands} commands, {facts.failed_commands} failed
          </span>
        ) : null}
      </p>
      {task.description ? <p className="small">{task.description}</p> : null}

      <h4 className="mission-h">What you can do</h4>
      <ActionButtons task={task} actions={actionViews(o, task)} control={control} where="drawer" />

      <h4 className="mission-h">Report</h4>
      {detail.error ? <ErrorNotice title="Cannot load the subtask" message={detail.error.message} code={detail.error.code} /> : null}
      {!d && !detail.error ? <p className="muted small">{task.task_id ? "Loading…" : "No task record yet."}</p> : null}
      {d && !report ? <p className="muted small">No structured report yet{task.summary ? `. Latest summary: ${task.summary}` : "."}</p> : null}
      {report ? (
        <div className="small">
          <p>
            {report.summary} <span className="muted">· the member's claim, {formatWhen(report.atMs, now)}</span>
          </p>
          <ClaimList title="Findings" items={report.findings.map((f) => `${f.severity ? `[${f.severity}] ` : ""}${f.title}${f.where ? ` (${f.where})` : ""}${f.detail ? `: ${f.detail}` : ""}`)} />
          <ClaimList title="Blockers" items={report.blockers} />
          <ClaimList title="Open questions" items={report.openQuestions} />
          <ClaimList title="Tests it says it ran" items={report.testsRun} />
          <ClaimList title="Files it says it changed" items={report.changedFiles} mono />
        </div>
      ) : null}

      <h4 className="mission-h">Supervisory findings</h4>
      {attention.length === 0 && notes.length === 0 && (facts?.signals.length ?? 0) === 0 ? (
        <p className="muted small">None.</p>
      ) : (
        <ul className="small mission-list">
          {attention.map((a) => (
            <li key={`a:${a.text}`}>
              <Badge tone={a.severity === "warning" ? "warn" : "error"}>{a.basis}</Badge> {a.text}
            </li>
          ))}
          {notes.map((n) => (
            <li key={`c:${n.seq}`}>
              <Badge tone={n.status === "verified" ? "ok" : "neutral"}>{CONTEXT_LABEL[n.status]}</Badge> {n.text}{" "}
              <span className="muted">· {n.source === "core" ? "Switchyard" : n.source.replace("agent:", "")}</span>
            </li>
          ))}
        </ul>
      )}

      <h4 className="mission-h">Interventions</h4>
      {interventions.length === 0 ? (
        <p className="muted small">None.</p>
      ) : (
        <ul className="small mission-list">
          {[...interventions].reverse().map((i) => (
            <li key={i.id}>
              <Badge tone={STATUS_LABEL[i.status][1]}>{STATUS_LABEL[i.status][0]}</Badge> {actionText(o, i)}, asked by {requesterText(o, i)}
              {i.decided_by ? `, decided by ${i.decided_by}` : ""}
              {i.outcome ? `: ${i.outcome}` : ""} <span className="muted">· {formatWhen(i.decided_ms ?? i.requested_ms, now)}</span>
            </li>
          ))}
        </ul>
      )}

      <h4 className="mission-h">Timeline</h4>
      {d && d.assignments.length === 0 ? <p className="muted small">No turns yet.</p> : null}
      {d ? (
        <ol className="small mission-list">
          {d.assignments.map((a) => (
            <li key={a.id}>
              <time title={formatTimestamp(a.created_at_ms)}>{formatClock(a.started_at_ms ?? a.created_at_ms)}</time>{" "}
              {turnLabel(a.step_key, a.role)} · {providerName(a.provider)}
              {a.actual_model ?? a.model ? ` · ${a.actual_model ?? a.model}` : ""} · {a.outcome ?? a.status}
              {a.ended_at_ms ? <span className="muted"> · ended {formatClock(a.ended_at_ms)}</span> : null}
            </li>
          ))}
        </ol>
      ) : null}

      {usage.length ? (
        <>
          <h4 className="mission-h">Usage</h4>
          <ol className="small mission-list">
            {usage.map((u, i) => (
              <li key={`${u.session_id}:${i}`}>
                session {shortId(u.session_id)} · {u.role} · {providerName(u.provider)} · {tokensText(u.totals)} tokens · cost {costText(u.totals)} ·{" "}
                {turnsText(u.totals)}
              </li>
            ))}
          </ol>
        </>
      ) : null}

      <h4 className="mission-h">Commands</h4>
      {sessions.length > 1 ? (
        <label className="small mission-field">
          Session{" "}
          <select className="input select" value={shownSession ?? ""} onChange={(e) => setSession(e.target.value)}>
            {sessions.map((s) => (
              <option key={s.session} value={s.session}>
                {s.label} · session {shortId(s.session)}
              </option>
            ))}
          </select>
        </label>
      ) : null}
      {shownSession ? <CommandLedger sessionId={shownSession} /> : <p className="muted small">No session yet.</p>}
    </div>
  );
}

function ClaimList({ title, items, mono = false }: { title: string; items: string[]; mono?: boolean }) {
  if (items.length === 0) return null;
  return (
    <>
      <p className="muted mission-claim-title">{title}</p>
      <ul className="mission-list">
        {items.map((i) => (
          <li key={i}>{mono ? <code>{i}</code> : i}</li>
        ))}
      </ul>
    </>
  );
}

// --- activity stream --------------------------------------------------------

const PAGE = 40;

function ActivityStream({ o }: { o: OrganizationInfo }) {
  const q = useCoreQuery(`organization-activity:${o.task_id}`, () => organizationActivity(o.task_id), {
    refreshOn: useCallback((e: EventEnvelope) => e.task_id === o.task_id && isOrganizationEvent(e), [o.task_id]),
  });
  const [filter, setFilter] = useState<StreamFilter>(NO_FILTER);
  const [shown, setShown] = useState(PAGE);
  const all = q.data ? streamItems(o, q.data.events) : [];
  const items = filterStream(all, filter);
  const set = (patch: Partial<StreamFilter>) => {
    setFilter({ ...filter, ...patch });
    setShown(PAGE);
  };
  const title = (k: string | null) => (k ? (o.agents.find((a) => a.key === k)?.title ?? k) : "");
  return (
    <section className="mission-stream" aria-labelledby="mission-stream-title">
      <h3 id="mission-stream-title" className="policy-section">
        Team activity
      </h3>
      <div className="mission-filters small">
        <label>
          Member{" "}
          <select className="input select" value={filter.member} onChange={(e) => set({ member: e.target.value })}>
            <option value="">All</option>
            {o.agents.map((a) => (
              <option key={a.key} value={a.key}>
                {a.title}
              </option>
            ))}
          </select>
        </label>
        <label>
          Subtask{" "}
          <select className="input select" value={filter.task} onChange={(e) => set({ task: e.target.value })}>
            <option value="">All</option>
            {o.tasks
              .filter((t) => t.parent !== null)
              .map((t) => (
                <option key={t.key} value={t.key}>
                  {t.title}
                </option>
              ))}
          </select>
        </label>
        <label>
          Kind{" "}
          <select className="input select" value={filter.kind} onChange={(e) => set({ kind: e.target.value as StreamKind | "" })}>
            <option value="">All</option>
            {(Object.keys(KIND_LABEL) as StreamKind[]).map((k) => (
              <option key={k} value={k}>
                {KIND_LABEL[k]}
              </option>
            ))}
          </select>
        </label>
        <label>
          Severity{" "}
          <select
            className="input select"
            value={filter.severity}
            onChange={(e) => set({ severity: e.target.value as StreamSeverity | "" })}
          >
            <option value="">All</option>
            <option value="attention">{SEVERITY_LABEL.attention} or worse</option>
            <option value="problem">{SEVERITY_LABEL.problem}</option>
          </select>
        </label>
        {filter.member || filter.task || filter.kind || filter.severity ? (
          <button type="button" className="link" onClick={() => set(NO_FILTER)}>
            Clear
          </button>
        ) : null}
      </div>
      {q.error ? <ErrorNotice title="Cannot load the activity" message={q.error.message} code={q.error.code} /> : null}
      {!q.data && !q.error ? <p className="muted small">Loading…</p> : null}
      {q.data && !q.data.complete ? (
        <p className="muted small">Only part of the team's activity is shown: older entries are left out.</p>
      ) : null}
      {q.data && items.length === 0 ? (
        <p className="muted small">{all.length === 0 ? "No activity yet." : "Nothing matches the filter."}</p>
      ) : null}
      <ol className="mission-events small">
        {items.slice(0, shown).map((i) => (
          <li key={i.seq} className={`mission-event ${i.severity}`}>
            <time title={formatTimestamp(i.atMs)}>{formatClock(i.atMs)}</time>
            {i.severity !== "info" ? <Badge tone={SEVERITY_TONE[i.severity]}>{SEVERITY_LABEL[i.severity]}</Badge> : null}
            <span className="mission-event-text">{i.text}</span>
            {i.member ? <span className="muted">{title(i.member)}</span> : null}
          </li>
        ))}
      </ol>
      {items.length > shown ? (
        <button type="button" className="link small" onClick={() => setShown(shown + PAGE)}>
          Show {Math.min(PAGE, items.length - shown)} more of {items.length - shown}
        </button>
      ) : null}
    </section>
  );
}
