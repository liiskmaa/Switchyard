import { useState } from "react";

import { Badge, Button } from "../../components/ui";
import type { OrganizationInfo } from "../../types/protocol";
import { decideIntervention, intervene } from "./api";
import { STATUS_LABEL, actionText, requesterText, splitInterventions } from "./interventions";

/**
 * Interventions on members' work (ADR 0055): proposals wait for the user's
 * approval with their reason, evidence and consequences; the user can stop
 * the running turn; every intervention's status and outcome stays visible.
 */
export function InterventionsCard({
  o,
  busy,
  act,
}: {
  o: OrganizationInfo;
  busy: boolean;
  act: (f: () => Promise<unknown>) => void;
}) {
  const [confirming, setConfirming] = useState(false);
  const { awaiting, history } = splitInterventions(o);
  const working = o.status !== "done" && o.status !== "cancelled" ? o.tasks.find((t) => t.state === "working") : undefined;
  const interrupting = (o.interventions ?? []).some(
    (i) => i.kind === "interrupt" && i.task === working?.key && i.status === "approved",
  );
  if (awaiting.length === 0 && history.length === 0 && !working) return null;
  return (
    <section aria-labelledby="org-interventions" className="interventions">
      <h3 id="org-interventions" className="policy-section">
        Interventions
      </h3>
      {awaiting.map((i) => (
        <div key={i.id} className="intervention intervention-awaiting">
          <p>
            <Badge tone="warn">{STATUS_LABEL[i.status][0]}</Badge> <strong>{requesterText(o, i)}</strong> proposes:{" "}
            {actionText(o, i)}
          </p>
          <p className="small">Why: {i.reason}</p>
          {i.evidence.length > 0 ? (
            <ul className="small muted">
              {i.evidence.map((e) => (
                <li key={e}>{e}</li>
              ))}
            </ul>
          ) : null}
          <p className="small">What happens: {i.consequences}</p>
          <span className="org-actions">
            <Button disabled={busy} onClick={() => act(() => decideIntervention(o.task_id, i.id, true))}>
              Approve
            </Button>
            <Button variant="ghost" disabled={busy} onClick={() => act(() => decideIntervention(o.task_id, i.id, false))}>
              Decline
            </Button>
          </span>
        </div>
      ))}
      {working && !interrupting ? (
        confirming ? (
          <div className="intervention">
            <p className="small">
              Interrupt the turn on “{working.title}”? It stops now, including any command it runs. The files it
              changed stay in the workspace and its session is kept; its supervisor reviews the interrupted work and
              decides what follows. Nothing is cancelled.
            </p>
            <span className="org-actions">
              <Button
                disabled={busy}
                onClick={() => {
                  setConfirming(false);
                  act(() => intervene(o.task_id, "interrupt", working.key, { reason: "stopped by the user" }));
                }}
              >
                Interrupt now
              </Button>
              <Button variant="ghost" disabled={busy} onClick={() => setConfirming(false)}>
                Keep working
              </Button>
            </span>
          </div>
        ) : (
          <Button variant="ghost" disabled={busy} onClick={() => setConfirming(true)}>
            Interrupt the running turn
          </Button>
        )
      ) : null}
      {history.length > 0 ? (
        <details className="small workflow-tech">
          <summary>History ({history.length})</summary>
          <ul className="intervention-history">
            {history.map((i) => (
              <li key={i.id}>
                <Badge tone={STATUS_LABEL[i.status][1]}>{STATUS_LABEL[i.status][0]}</Badge> {actionText(o, i)}, asked by{" "}
                {requesterText(o, i)}
                {i.decided_by ? `, decided by ${i.decided_by}` : ""}
                {i.outcome ? `: ${i.outcome}` : ""}
              </li>
            ))}
          </ul>
        </details>
      ) : null}
    </section>
  );
}
