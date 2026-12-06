import { useCallback } from "react";

import { Badge, EmptyState, ErrorNotice, Panel } from "../../components/ui";
import { providerName } from "../../lib/agents";
import { formatClock, formatTimestamp } from "../../lib/format";
import { useNow } from "../../lib/useNow";
import { useCoreQuery } from "../../stores/useCoreQuery";
import type { CommandRecord, EventEnvelope } from "../../types/protocol";
import { listCommands } from "./api";
import { commandTitle, durationText, notExposedText, splitRedacted, statusLabel, statusTone } from "./ledger";

/** Text with Core's redaction marks shown as such. */
export function Redactable({ text }: { text: string }) {
  return (
    <>
      {splitRedacted(text).map((p, i) =>
        p.redacted ? (
          <span key={i} className="redacted" title="Hidden by Switchyard: it looked like a secret">
            {p.text}
          </span>
        ) : (
          p.text
        ),
      )}
    </>
  );
}

function Row({ c, now }: { c: CommandRecord; now: number }) {
  const duration = c.status === "running" ? now - c.started_at_ms : c.duration_ms;
  const has = (s: string | null) => s !== null && s !== "";
  return (
    <li className="ledger-row">
      <details>
        <summary>
          <time className="tl-time" title={formatTimestamp(c.started_at_ms)}>
            {formatClock(c.started_at_ms)}
          </time>
          <Badge tone={statusTone(c)}>{statusLabel(c)}</Badge>
          <code className="ledger-command">
            <Redactable text={commandTitle(c)} />
          </code>
          <span className="muted small ledger-time">
            {durationText(duration)}
            {c.run_ms !== null ? ` · ran ${durationText(c.run_ms)}` : ""}
          </span>
        </summary>
        <div className="ledger-detail small">
          {c.cwd ? (
            <p className="muted">
              in <code>{c.cwd}</code>
            </p>
          ) : null}
          {has(c.output) ? (
            <pre className="code-block">
              <Redactable text={c.output ?? ""} />
            </pre>
          ) : c.status === "running" ? (
            <p className="muted">No output yet.</p>
          ) : (
            <p className="muted">No output.</p>
          )}
          {has(c.stderr) ? (
            <>
              <p className="muted">stderr</p>
              <pre className="code-block ledger-stderr">
                <Redactable text={c.stderr ?? ""} />
              </pre>
            </>
          ) : null}
          {c.output_truncated ? <p className="muted">Long output: its start and end are kept.</p> : null}
        </div>
      </details>
    </li>
  );
}

/**
 * The session's commands and tool calls as Core recorded them (ADR 0051): what ran,
 * for how long, and how it ended. Secrets are removed by Core before anything is
 * stored or shown; this is best-effort pattern matching, not a guarantee.
 */
export function CommandLedger({ sessionId }: { sessionId: string }) {
  const q = useCoreQuery(`commands:${sessionId}`, () => listCommands(sessionId), {
    refreshOn: useCallback(
      (e: EventEnvelope) => e.session_id === sessionId && e.event_type.startsWith("agent.tool_"),
      [sessionId],
    ),
  });
  const now = useNow(1000);
  const data = q.data;
  const gaps = data ? notExposedText(providerName(data.provider), data.not_exposed) : null;
  return (
    <Panel title="Commands and tools">
      {q.error ? <ErrorNotice title="Cannot load the commands" message={q.error.message} code={q.error.code} /> : null}
      {data && data.commands.length === 0 ? (
        <EmptyState icon="activity" title="No commands yet">
          Commands and tool calls appear here as the agent runs them.
        </EmptyState>
      ) : null}
      {data && data.commands.length > 0 ? (
        <>
          <p className="muted small">
            {data.total > data.commands.length ? `The newest ${data.commands.length} of ${data.total} calls. ` : ""}
            {gaps}
          </p>
          <ol className="ledger">
            {data.commands.map((c) => (
              <Row key={c.call_id} c={c} now={now} />
            ))}
          </ol>
        </>
      ) : null}
    </Panel>
  );
}
