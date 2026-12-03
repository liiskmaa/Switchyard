import { useState } from "react";

import { Badge, Button, ErrorNotice } from "../../components/ui";
import { toCoreError, type CoreRequestError } from "../../lib/core";
import { useCoreQuery } from "../../stores/useCoreQuery";
import type { DiagnosisInfo } from "../../types/protocol";
import { getDiagnosis, instructOrganization, isDiagnosisEvent, isOrganizationEvent, isWorkflowEvent } from "./api";

const CAUSE: Record<DiagnosisInfo["cause"], string> = {
  provider: "the AI provider",
  agent: "an agent's behaviour",
  task: "the task itself",
  environment: "the machine or repository",
  switchyard: "Switchyard itself",
  unknown: "unclear",
};

function bugReport(d: DiagnosisInfo): string {
  const b = d.bug;
  if (!b) return "";
  return [
    `## ${b.title}`,
    "",
    `**Observed:** ${b.observed}`,
    "",
    `**Expected:** ${b.expected}`,
    "",
    `**To reproduce:** ${b.reproduce}`,
    "",
    `**Diagnosis (${d.by}):** ${d.summary}`,
    ...(d.evidence.length > 0 ? ["", "**Evidence:**", ...d.evidence.map((e) => `- ${e}`)] : []),
  ].join("\n");
}

/**
 * Why the work stopped, as Switchyard's diagnostician (ADR 0050) sees it from
 * Core's records: an independent agent's claim, what it suggests, and what
 * Switchyard already did. A suspected Switchyard bug comes with a report to copy.
 */
export function DiagnosisCard({ taskId, team, onChanged }: { taskId: string; team: boolean; onChanged: () => void }) {
  const q = useCoreQuery(`diagnosis:${taskId}`, () => getDiagnosis(taskId), {
    refreshOn: (e) => isDiagnosisEvent(e, taskId) || ((isWorkflowEvent(e) || isOrganizationEvent(e)) && e.task_id === taskId),
    intervalMs: 15_000,
  });
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<CoreRequestError | null>(null);
  const r = q.data;
  if (!r) return null;
  const d = r.diagnosis ?? null;
  if (!d) {
    if (r.running) return <p className="muted small diagnosis-pending">Switchyard is looking into why it stopped…</p>;
    if (r.last_error) return <p className="muted small">Switchyard could not diagnose this stop: {r.last_error}</p>;
    return null;
  }
  const send = (text: string) =>
    void (async () => {
      setBusy(true);
      setError(null);
      try {
        await instructOrganization(taskId, text);
        onChanged();
      } catch (e) {
        setError(toCoreError(e));
      } finally {
        setBusy(false);
      }
    })();
  return (
    <div className="diagnosis-card">
      <p className="small">
        <strong>Switchyard&apos;s diagnosis</strong> <Badge tone={d.cause === "switchyard" ? "error" : "accent"}>cause: {CAUSE[d.cause]}</Badge>{" "}
        <span className="muted">by {d.by}, an independent agent; check before relying on it</span>
      </p>
      <p className="small">{d.summary}</p>
      {d.message ? (
        <p className="small">
          <strong>Suggested:</strong> {d.message}
        </p>
      ) : null}
      {d.applied ? <p className="small stuck-done">Switchyard did: {d.applied}</p> : null}
      {d.evidence.length > 0 ? (
        <details className="small muted">
          <summary>Evidence</summary>
          <ul className="findings">
            {d.evidence.map((e) => (
              <li key={e}>{e}</li>
            ))}
          </ul>
        </details>
      ) : null}
      {d.bug ? (
        <div className="small">
          <p>
            <strong>Looks like a Switchyard bug:</strong> {d.bug.title}
          </p>
          <details className="muted">
            <summary>Bug report</summary>
            <pre className="mono diagnosis-bug">{bugReport(d)}</pre>
          </details>
        </div>
      ) : null}
      {error ? <ErrorNotice title="Not sent" message={error.message} code={error.code} /> : null}
      <div className="form-actions start">
        {team && d.remedy === "message_lead" && !d.applied && d.message ? (
          <Button disabled={busy} onClick={() => send(d.message ?? "")}>
            Send the suggestion to the lead
          </Button>
        ) : null}
        {d.bug ? (
          <Button
            variant="ghost"
            onClick={() =>
              void navigator.clipboard.writeText(bugReport(d)).then(() => {
                setCopied(true);
              })
            }
          >
            {copied ? "Copied" : "Copy the bug report"}
          </Button>
        ) : null}
      </div>
    </div>
  );
}
