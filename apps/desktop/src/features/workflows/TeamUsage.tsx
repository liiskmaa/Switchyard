// The team's usage (ADR 0053): mission total, budget, per member and per
// provider and model. Read from Core's journal; nothing here is computed from
// agents' claims.
import { formatTokens } from "../../lib/format";
import { providerName } from "../../lib/agents";
import type { OrganizationInfo, UsageRow, UsageTotals } from "../../types/protocol";
import { budgetLines, costText, tokensText, turnsText } from "./usage";

function memberName(o: OrganizationInfo, r: UsageRow): string {
  if (r.agent) return o.agents.find((a) => a.key === r.agent)?.title ?? r.agent;
  const role = r.roles.join(", ");
  if (role === "check") return "Checks (goal check, diagnostician, task supervisor)";
  return `${role || "Session"} (member not recorded)`;
}

function modelText(r: UsageRow): string {
  return `${providerName(r.provider)} · ${r.model ?? "model not reported"}`;
}

function Figures({ t }: { t: UsageTotals }) {
  return (
    <>
      <span title="Input tokens the provider processed fresh">
        {tokensText(t, Math.max(0, t.input_tokens - t.cached_input_tokens))}
      </span>
      <span title="Input tokens read again from the provider's cache (the conversation so far)">
        {tokensText(t, t.cached_input_tokens)}
      </span>
      <span>{tokensText(t, t.output_tokens)}</span>
      <span className="usage-total">{tokensText(t)}</span>
      <span>{costText(t)}</span>
    </>
  );
}

export function TeamUsage({ o }: { o: OrganizationInfo }) {
  const b = o.usage.breakdown;
  if (!b) return <p className="muted small">Usage is not available from this Core.</p>;
  const t = b.total;
  return (
    <div className="team-usage">
      <p>
        Mission: <strong>{tokensText(t)}</strong> tokens in {turnsText(t)}
        {t.unsuccessful_tokens > 0 ? ` · failed or interrupted turns used ${formatTokens(t.unsuccessful_tokens)}` : ""}
        {t.retried_tokens > 0 ? ` · retries used ${formatTokens(t.retried_tokens)}` : ""}
      </p>
      {t.turns_without_tokens > 0 ? (
        <p className="muted small">
          {t.turns_without_tokens} {t.turns_without_tokens === 1 ? "turn" : "turns"} reported no token counts (an
          interrupted or failed turn, or one whose CLI stopped mid-turn): totals marked ≥ are lower bounds.
        </p>
      ) : null}
      <ul className="usage-budget">
        {budgetLines(o.limits, t, o.usage).map((l) => (
          <li key={l.label} className={l.lowerBound ? "muted" : undefined}>
            {l.label}
          </li>
        ))}
      </ul>
      <div className="usage-table" role="table" aria-label="Usage by member">
        <div className="usage-row usage-head" role="row">
          <span>Member</span>
          <span>Provider · model</span>
          <span>Turns</span>
          <span>Uncached in</span>
          <span>Cached in</span>
          <span>Output</span>
          <span>Total</span>
          <span>Est. cost</span>
        </div>
        {b.members.map((r) => (
          <div className="usage-row" role="row" key={`${r.agent ?? r.roles.join()}-${r.provider}`}>
            <span title={[r.roles.join(", "), r.tasks.length ? `tasks: ${r.tasks.join(", ")}` : ""].filter(Boolean).join(" · ")}>
              {memberName(o, r)}
            </span>
            <span>{modelText(r)}</span>
            <span>{turnsText(r.totals)}</span>
            <Figures t={r.totals} />
          </div>
        ))}
      </div>
      <div className="usage-table" role="table" aria-label="Usage by provider and model">
        <div className="usage-row usage-head" role="row">
          <span>Provider · model</span>
          <span />
          <span>Turns</span>
          <span>Uncached in</span>
          <span>Cached in</span>
          <span>Output</span>
          <span>Total</span>
          <span>Est. cost</span>
        </div>
        {b.models.map((r) => (
          <div className="usage-row" role="row" key={`${r.provider}-${r.model ?? ""}`}>
            <span>{modelText(r)}</span>
            <span />
            <span>{turnsText(r.totals)}</span>
            <Figures t={r.totals} />
          </div>
        ))}
      </div>
      <p className="muted small">
        Tokens are measured: what each CLI reported per turn. Cached input is context the provider read again from its
        cache. Est. cost is an estimate: Claude's price of a turn at API rates; Codex and Gemini report none. It is not
        what a subscription login pays, and no provider reports actual billing.
      </p>
    </div>
  );
}
