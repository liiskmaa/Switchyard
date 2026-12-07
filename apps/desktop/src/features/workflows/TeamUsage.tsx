// The team's usage (ADR 0053): mission total, budget, per member and per
// provider and model. Read from Core's journal; nothing here is computed from
// agents' claims.
import { formatTokens } from "../../lib/format";
import { providerName } from "../../lib/agents";
import type { OrganizationInfo, UsageRow, UsageTotals } from "../../types/protocol";
import { budgetLines, cacheWriteText, costText, otherInputTokens, tokensText, turnsText } from "./usage";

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
      <span title="Input neither read from nor written to the provider's cache. Turns that did not report cache writes (Claude turns before this version) still have them here.">
        {tokensText(t, otherInputTokens(t))}
      </span>
      <span title="Input written to the provider's cache (priced above fresh input by Claude)">{cacheWriteText(t)}</span>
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
      {t.requests != null ? (
        <p className="muted small">
          {formatTokens(t.requests)} model requests
          {t.max_context_tokens != null ? ` · largest context read by one request ${formatTokens(t.max_context_tokens)}` : ""}
          {t.reasoning_tokens != null ? ` · reasoning ${formatTokens(t.reasoning_tokens)} (inside output)` : ""}
          {(t.turns_without_requests ?? 0) > 0 ? ` · ${t.turns_without_requests} turns without request counts` : ""}
        </p>
      ) : null}
      {(t.turns_partial ?? 0) > 0 ? (
        <p className="muted small">
          {t.turns_partial} interrupted {t.turns_partial === 1 ? "turn is" : "turns are"} counted by input only (the CLI
          reported no final usage): totals marked ≥ are lower bounds.
        </p>
      ) : null}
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
          <span>Other in</span>
          <span>Cache writes</span>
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
          <span>Other in</span>
          <span>Cache writes</span>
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
        cache; cache writes are context stored for later turns. Reasoning tokens are part of output, never added
        again. Est. cost is an estimate: Claude's price of a turn at API rates; Codex and Gemini report none. It is not
        what a subscription login pays, and no provider reports actual billing.
      </p>
    </div>
  );
}
