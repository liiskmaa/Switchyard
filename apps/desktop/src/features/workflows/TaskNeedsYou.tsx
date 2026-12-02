import { useState } from "react";

import { Button, ErrorNotice } from "../../components/ui";
import { toCoreError, type CoreRequestError } from "../../lib/core";
import { formatWhen } from "../../lib/format";
import { useCoreQuery } from "../../stores/useCoreQuery";
import type { TaskDetail } from "../../types/protocol";
import { isApprovalEvent } from "../agents/api";
import { sendNote } from "../tasks/api";
import { ApprovalCard } from "../approvals/ApprovalCard";
import {
  answerOrganization,
  cancelWorkflow,
  decideScope,
  getOrganization,
  instructOrganization,
  isOrganizationEvent,
  pendingApprovals,
  resumeWorkflow,
} from "./api";
import { DeliveryPanel } from "./DeliveryPanel";
import { DiagnosisCard } from "./DiagnosisCard";
import { NextStepPreview } from "./NextStepPreview";
import { StuckCard, useStuck } from "./StuckCard";
import { humanizeSteps, stepName } from "./labels";

/** Whether the task's delivery step is waiting for the user (shown in "Needs you"). */
export const deliveryNeedsYou = (d: TaskDetail): boolean =>
  d.workflow?.stage === "delivery" && d.workflow.status === "waiting";

/**
 * The one thing on this task that waits for the user, shown first: an
 * agent's permission request, a workflow that stopped and says why, or the
 * delivery step that is the user's to take.
 */
export function TaskNeedsYou({ detail, onChanged }: { detail: TaskDetail; onChanged: () => void }) {
  const w = detail.workflow;
  const session = detail.task.open_assignment?.session_id ?? null;
  const approvals = useCoreQuery(`task-approvals:${session ?? "none"}`, () => (session ? pendingApprovals(session) : Promise.resolve([])), {
    refreshOn: isApprovalEvent,
    intervalMs: 5_000,
  });
  const organizing = w?.definition === "organization";
  const org = useCoreQuery(`needs-org:${detail.task.id}:${organizing}`, () => (organizing ? getOrganization(detail.task.id) : Promise.resolve(null)), {
    refreshOn: isOrganizationEvent,
  });
  const stuckAll = useStuck();
  const stuck = (stuckAll.data ?? []).find((s) => s.task_id === detail.task.id) ?? null;
  const [answer, setAnswer] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<CoreRequestError | null>(null);
  const question = org.data?.question ?? null;
  // An engineering step's agent asked something: only the answer continues it.
  const asked = w?.question ?? null;
  const pending = approvals.data ?? [];
  const delivery = deliveryNeedsYou(detail);
  const stopped = w?.status === "waiting" && !delivery;
  const proposed = (org.data?.tasks ?? []).filter((t) => t.state === "proposed");
  if (pending.length === 0 && !stopped && !delivery && !stuck && proposed.length === 0) return null;
  const act = (f: () => Promise<unknown>) =>
    void (async () => {
      setBusy(true);
      setError(null);
      try {
        await f();
        onChanged();
      } catch (e) {
        setError(toCoreError(e));
      } finally {
        setBusy(false);
      }
    })();
  return (
    <section className="needs-you" aria-labelledby="task-needs-you">
      <h2 id="task-needs-you" className="home-heading">
        Needs you
      </h2>
      {stuck ? <StuckCard item={stuck} onChanged={onChanged} /> : null}
      {proposed.map((t) => (
        <div key={t.key} className="needs-card">
          <p>
            <strong>The lead wants to add work outside the agreed plan:</strong> {t.title}
          </p>
          {t.description ? <p className="small">{t.description}</p> : null}
          <p className="small muted">
            Nothing of it starts unless you approve. Decline to keep the team on the objective; the lead is told either way.
          </p>
          <div className="form-actions start">
            <Button
              variant="primary"
              disabled={busy}
              onClick={() =>
                act(async () => {
                  await decideScope(detail.task.id, t.key, true);
                  org.refresh();
                })
              }
            >
              Approve
            </Button>
            <Button
              disabled={busy}
              onClick={() =>
                act(async () => {
                  await decideScope(detail.task.id, t.key, false);
                  org.refresh();
                })
              }
            >
              Decline
            </Button>
          </div>
        </div>
      ))}
      {pending.map((a) => (
        <ApprovalCard
          key={a.id}
          approval={a}
          onDecided={() => {
            approvals.refresh();
            onChanged();
          }}
        />
      ))}
      {stopped && w && question ? (
        <div className="needs-card">
          <p>{question}</p>
          <textarea
            className="input textarea"
            rows={2}
            aria-label="Your answer"
            placeholder="Your answer"
            value={answer}
            onChange={(e) => setAnswer(e.target.value)}
          />
          {error ? <ErrorNotice title="Not sent" message={error.message} code={error.code} /> : null}
          <div className="form-actions start">
            <Button
              variant="primary"
              disabled={busy || answer.trim() === ""}
              onClick={() =>
                act(async () => {
                  await answerOrganization(w.task_id, answer.trim());
                  setAnswer("");
                  org.refresh();
                })
              }
            >
              Send answer
            </Button>
            <Button variant="ghost" disabled={busy} onClick={() => act(() => cancelWorkflow(w.task_id))}>
              Stop the team
            </Button>
          </div>
        </div>
      ) : null}
      {stopped && w && asked ? (
        <div className="needs-card">
          <p className="small muted">{w.step_key ? stepName(w.step_key) : "The agent"} asks:</p>
          <p>{asked}</p>
          <textarea
            className="input textarea"
            rows={3}
            aria-label="Your answer to the agent"
            placeholder="Your answer: the agent continues as soon as it is sent"
            value={answer}
            onChange={(e) => setAnswer(e.target.value)}
          />
          {error ? <ErrorNotice title="Not sent" message={error.message} code={error.code} /> : null}
          <div className="form-actions start">
            <Button
              variant="primary"
              disabled={busy || answer.trim() === ""}
              onClick={() =>
                act(async () => {
                  const r = await sendNote(w.task_id, answer.trim());
                  setAnswer("");
                  if (!r.delivered) {
                    throw new Error("The answer is saved and goes with the step's next run: the agent's session is not running right now.");
                  }
                })
              }
            >
              Send answer
            </Button>
            <Button variant="ghost" disabled={busy} onClick={() => act(() => cancelWorkflow(w.task_id))}>
              Stop the workflow
            </Button>
          </div>
        </div>
      ) : null}
      {stopped && w && !asked && w.step_through && w.next_step ? <NextStepPreview w={w} onChanged={onChanged} /> : null}
      {stopped && w && !question && !asked && !(w.step_through && w.next_step) ? (
        <div className="needs-card">
          <p>{humanizeSteps(w.reason ?? "")}</p>
          {typeof w.retry_at_ms !== "number" ? <DiagnosisCard taskId={w.task_id} team={organizing} onChanged={onChanged} /> : null}
          {typeof w.retry_at_ms === "number" ? (
            <p className="muted small">
              Nothing to do: {organizing ? "the team continues" : "the step runs again"} by itself at {formatWhen(w.retry_at_ms)}.
            </p>
          ) : null}
          {organizing ? (
            <textarea
              className="input textarea"
              rows={3}
              aria-label="Message the lead"
              placeholder="Message the lead: it decides how the team continues from what you write"
              value={answer}
              onChange={(e) => setAnswer(e.target.value)}
            />
          ) : null}
          {error ? <ErrorNotice title="Not done" message={error.message} code={error.code} /> : null}
          <div className="form-actions start">
            {organizing ? (
              <Button
                variant="primary"
                disabled={busy || answer.trim() === ""}
                onClick={() =>
                  act(async () => {
                    await instructOrganization(w.task_id, answer.trim());
                    setAnswer("");
                    org.refresh();
                  })
                }
              >
                Send to the lead
              </Button>
            ) : null}
            <Button
              variant={organizing ? "default" : "primary"}
              disabled={busy}
              onClick={() => act(() => resumeWorkflow(w.task_id))}
            >
              {w.resume_action ? `Resume: ${w.resume_action}` : "Resume"}
            </Button>
            <Button variant="ghost" disabled={busy} onClick={() => act(() => cancelWorkflow(w.task_id))}>
              Stop the workflow
            </Button>
          </div>
        </div>
      ) : null}
      {delivery ? <DeliveryPanel detail={detail} onChanged={onChanged} /> : null}
    </section>
  );
}
