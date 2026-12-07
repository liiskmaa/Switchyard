//! Usage accounting (ADR 0053), without I/O.
//!
//! The journal is the only record of usage: every `agent.turn_started` and
//! `agent.turn_completed` of a session. This module turns one session's events
//! into turns, marks retries, adds turns up and groups them by member and by
//! provider and model. Core reads the events and says who each session worked
//! for; nothing here is stored, so a total is the same after a restart.
//!
//! Rules:
//! - Tokens are **measured**: the counts a CLI reported for one turn (the
//!   adapters already turn running totals into per-turn counts). A turn without
//!   counts is counted as a turn without tokens, never as 0 tokens.
//! - Cost is an **estimate**: Claude's price of a turn at API rates, also when a
//!   subscription login pays nothing per token. No provider reports what an
//!   account was charged; actual billing is unavailable.
//! - A turn that started but has no `agent.turn_completed` (the session ended
//!   or crashed mid-turn) is **unrecorded**: its usage is unavailable.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Token counts of one turn, as its CLI reported them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    /// Prompt tokens, cache reads and writes included.
    pub input_tokens: u64,
    /// The part of `input_tokens` read from the provider's cache.
    pub cached_input_tokens: u64,
    /// The part of `input_tokens` written to the provider's cache; `None` when
    /// the provider did not report it, and for turns journaled before ADR 0058
    /// (Claude's were inside `input_tokens`, indistinguishable).
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: u64,
    /// Reasoning tokens as reported (ADR 0058); `None` when unreported and for
    /// turns journaled before. Never added to `total_tokens`.
    pub reasoning_tokens: Option<u64>,
    pub total_tokens: u64,
}

impl Tokens {
    /// The counts of an `agent.turn_completed` `usage` value; `None` when the
    /// CLI reported none (no `total_tokens`).
    pub fn from_usage(usage: Option<&Value>) -> Option<Self> {
        let u = usage?;
        let n = |k: &str| u.get(k).and_then(Value::as_u64);
        Some(Self {
            total_tokens: n("total_tokens")?,
            input_tokens: n("input_tokens").unwrap_or(0),
            cached_input_tokens: n("cached_input_tokens").unwrap_or(0),
            cache_write_tokens: n("cache_write_tokens"),
            output_tokens: n("output_tokens").unwrap_or(0),
            reasoning_tokens: n("reasoning_tokens"),
        })
    }
}

/// A turn's model requests as observed (ADR 0058, `agent.turn_completed`
/// `requests`): input side only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requests {
    pub requests: u32,
    pub max_context_tokens: u64,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
}

impl Requests {
    /// `None` when the event has none (Gemini, or journaled before ADR 0058).
    pub fn from_value(v: Option<&Value>) -> Option<Self> {
        serde_json::from_value(v?.clone()).ok().filter(|r: &Self| r.requests > 0)
    }
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    Completed,
    Failed,
    Interrupted,
    /// Started, but no `agent.turn_completed` was journaled: usage unavailable.
    Unrecorded,
    /// Still running in a live session.
    Running,
}

/// One session event that matters for usage, in journal order.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    Started,
    Completed {
        success: bool,
        interrupted: bool,
        tokens: Option<Tokens>,
        cost_usd: Option<f64>,
        requests: Option<Requests>,
    },
}

/// One agent turn.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub ended: Ended,
    pub tokens: Option<Tokens>,
    /// Claude's API-price estimate for this turn.
    pub cost_usd: Option<f64>,
    /// The turn repeats work after an unsuccessful turn (see [`mark_retries`]
    /// and Core's member rule).
    pub retry: bool,
    /// Its model requests as observed (ADR 0058).
    pub requests: Option<Requests>,
}

impl Ended {
    fn unsuccessful(self) -> bool {
        matches!(self, Self::Failed | Self::Interrupted | Self::Unrecorded)
    }
}

/// A session's turns. Every completion is a turn (a completion without a
/// start counts too); starts left without a completion are `Running` while the
/// session is live and `Unrecorded` once it ended.
pub fn turns(events: &[SessionEvent], live: bool) -> Vec<Turn> {
    let mut out = Vec::new();
    let mut open = 0u32;
    for e in events {
        match e {
            SessionEvent::Started => open += 1,
            SessionEvent::Completed { success, interrupted, tokens, cost_usd, requests } => {
                open = open.saturating_sub(1);
                let ended = match (success, interrupted) {
                    (_, true) => Ended::Interrupted,
                    (true, false) => Ended::Completed,
                    (false, false) => Ended::Failed,
                };
                out.push(Turn {
                    ended,
                    tokens: *tokens,
                    cost_usd: *cost_usd,
                    retry: false,
                    requests: *requests,
                });
            }
        }
    }
    let rest = if live { Ended::Running } else { Ended::Unrecorded };
    out.extend((0..open).map(|_| Turn {
        ended: rest,
        tokens: None,
        cost_usd: None,
        retry: false,
        requests: None,
    }));
    out
}

/// A supervisor's session: a turn that follows a failed, interrupted or
/// unrecorded turn of the same session is a retry (the team asks the same
/// supervisor again).
pub fn mark_retries(turns: &mut [Turn]) {
    for i in 1..turns.len() {
        if turns[i - 1].ended.unsuccessful() {
            turns[i].retry = true;
        }
    }
}

/// Turns added up. Token sums are over the turns that reported counts; the
/// turns that did not are counted in `turns_without_tokens`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub turns: u32,
    pub completed: u32,
    pub failed: u32,
    pub interrupted: u32,
    /// Started without a recorded end: usage unavailable.
    pub unrecorded: u32,
    pub running: u32,
    pub retried: u32,
    /// Ended turns without token counts (unrecorded ones included).
    pub turns_without_tokens: u32,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    /// Tokens of failed and interrupted turns (part of `total_tokens`).
    pub unsuccessful_tokens: u64,
    /// Tokens of retried turns (part of `total_tokens`).
    pub retried_tokens: u64,
    /// Sum of the turns' API-price estimates; `None` when no turn reported one.
    #[serde(default)]
    pub estimated_cost_usd: Option<f64>,
    /// Ended turns without a cost estimate.
    pub turns_without_cost: u32,
    /// Cache writes (part of `input_tokens`), summed over the turns that
    /// reported them; `None` when none did (ADR 0058).
    #[serde(default)]
    pub cache_write_tokens: Option<u64>,
    /// Ended turns whose counts do not say how much was written to the cache.
    #[serde(default)]
    pub turns_without_cache_write: u32,
    /// Reasoning tokens, summed over the turns that reported them; `None` when
    /// none did. Informational: never part of `total_tokens`.
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    #[serde(default)]
    pub turns_without_reasoning: u32,
    /// Model requests, over the turns whose requests were observed.
    #[serde(default)]
    pub requests: Option<u64>,
    #[serde(default)]
    pub turns_without_requests: u32,
    /// The largest context one request read.
    #[serde(default)]
    pub max_context_tokens: Option<u64>,
    /// Ended turns without final usage whose requests were observed (an
    /// interrupted Claude turn): their input side is in the token sums, their
    /// output is not, so the sums are lower bounds. Not in `turns_without_tokens`.
    #[serde(default)]
    pub turns_partial: u32,
}

fn add_opt(a: &mut Option<u64>, b: Option<u64>) {
    if let Some(b) = b {
        *a = Some(a.unwrap_or(0) + b);
    }
}

/// What is known about a total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    /// No ended turn yet.
    None,
    /// Every ended turn reported it.
    Measured,
    /// Some ended turns did not report it: the sum is a lower bound.
    Partial,
    /// No ended turn reported it.
    Unavailable,
}

impl Totals {
    pub fn add(&mut self, t: &Turn) {
        self.turns += 1;
        match t.ended {
            Ended::Completed => self.completed += 1,
            Ended::Failed => self.failed += 1,
            Ended::Interrupted => self.interrupted += 1,
            Ended::Unrecorded => self.unrecorded += 1,
            Ended::Running => self.running += 1,
        }
        if t.retry {
            self.retried += 1;
        }
        if t.ended == Ended::Running {
            return;
        }
        // What the turn counts: its final usage, or else the input side of the
        // requests that were observed (output missing: a lower bound).
        let counted = match (t.tokens, t.requests) {
            (Some(k), _) => {
                self.input_tokens += k.input_tokens;
                self.cached_input_tokens += k.cached_input_tokens;
                self.output_tokens += k.output_tokens;
                self.total_tokens += k.total_tokens;
                match k.cache_write_tokens {
                    Some(w) => add_opt(&mut self.cache_write_tokens, Some(w)),
                    None => self.turns_without_cache_write += 1,
                }
                match k.reasoning_tokens {
                    Some(r) => add_opt(&mut self.reasoning_tokens, Some(r)),
                    None => self.turns_without_reasoning += 1,
                }
                Some(k.total_tokens)
            }
            (None, Some(r)) => {
                self.input_tokens += r.input_tokens;
                self.cached_input_tokens += r.cached_input_tokens;
                self.total_tokens += r.input_tokens;
                match r.cache_write_tokens {
                    Some(w) => add_opt(&mut self.cache_write_tokens, Some(w)),
                    None => self.turns_without_cache_write += 1,
                }
                self.turns_without_reasoning += 1;
                self.turns_partial += 1;
                Some(r.input_tokens)
            }
            (None, None) => {
                self.turns_without_tokens += 1;
                self.turns_without_cache_write += 1;
                self.turns_without_reasoning += 1;
                None
            }
        };
        if let Some(n) = counted {
            if matches!(t.ended, Ended::Failed | Ended::Interrupted) {
                self.unsuccessful_tokens += n;
            }
            if t.retry {
                self.retried_tokens += n;
            }
        }
        match t.requests {
            Some(r) => {
                add_opt(&mut self.requests, Some(u64::from(r.requests)));
                self.max_context_tokens =
                    Some(self.max_context_tokens.unwrap_or(0).max(r.max_context_tokens));
            }
            None => self.turns_without_requests += 1,
        }
        match t.cost_usd {
            Some(c) if c.is_finite() && c >= 0.0 => {
                self.estimated_cost_usd = Some(self.estimated_cost_usd.unwrap_or(0.0) + c);
            }
            _ => self.turns_without_cost += 1,
        }
    }

    pub fn merge(&mut self, o: &Totals) {
        self.turns += o.turns;
        self.completed += o.completed;
        self.failed += o.failed;
        self.interrupted += o.interrupted;
        self.unrecorded += o.unrecorded;
        self.running += o.running;
        self.retried += o.retried;
        self.turns_without_tokens += o.turns_without_tokens;
        self.input_tokens += o.input_tokens;
        self.cached_input_tokens += o.cached_input_tokens;
        self.output_tokens += o.output_tokens;
        self.total_tokens += o.total_tokens;
        self.unsuccessful_tokens += o.unsuccessful_tokens;
        self.retried_tokens += o.retried_tokens;
        if let Some(c) = o.estimated_cost_usd {
            self.estimated_cost_usd = Some(self.estimated_cost_usd.unwrap_or(0.0) + c);
        }
        self.turns_without_cost += o.turns_without_cost;
        add_opt(&mut self.cache_write_tokens, o.cache_write_tokens);
        self.turns_without_cache_write += o.turns_without_cache_write;
        add_opt(&mut self.reasoning_tokens, o.reasoning_tokens);
        self.turns_without_reasoning += o.turns_without_reasoning;
        add_opt(&mut self.requests, o.requests);
        self.turns_without_requests += o.turns_without_requests;
        if let Some(m) = o.max_context_tokens {
            self.max_context_tokens = Some(self.max_context_tokens.unwrap_or(0).max(m));
        }
        self.turns_partial += o.turns_partial;
    }

    /// Turns that ended (all but the running ones).
    pub fn ended(&self) -> u32 {
        self.turns - self.running
    }

    pub fn token_coverage(&self) -> Coverage {
        match coverage(self.ended(), self.turns_without_tokens) {
            // Partial turns count their input only.
            Coverage::Measured if self.turns_partial > 0 => Coverage::Partial,
            c => c,
        }
    }

    /// Input neither read from nor written to the cache. When some turns did
    /// not report their cache writes, those are still inside this figure.
    pub fn uncached_input_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_sub(self.cached_input_tokens)
            .saturating_sub(self.cache_write_tokens.unwrap_or(0))
    }

    /// Turns whose counts are not all there: without any, or partial.
    pub fn turns_lacking_counts(&self) -> u32 {
        self.turns_without_tokens + self.turns_partial
    }

    pub fn cost_coverage(&self) -> Coverage {
        coverage(self.ended(), self.turns_without_cost)
    }
}

fn coverage(ended: u32, missing: u32) -> Coverage {
    match (ended, missing) {
        (0, _) => Coverage::None,
        (_, 0) => Coverage::Measured,
        (e, m) if m >= e => Coverage::Unavailable,
        _ => Coverage::Partial,
    }
}

/// Who a session worked for, as far as Core's records say.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    /// The team member's key; `None` when the records do not say (outside a
    /// team, a side check, or a turn recorded before attribution existed).
    pub agent: Option<String>,
    /// `lead`, `supervisor`, an assignment role (`investigate`, `implement`,
    /// `review`, ...) or `check` (goal check, diagnostician or task supervisor).
    pub role: String,
    /// The team task key (`org:<key>#n` assignments), when there is one.
    pub task: Option<String>,
    pub provider: String,
    /// The model the CLI reported (or was asked for); `None` when neither is known.
    pub model: Option<String>,
}

/// One session's usage and who it worked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionUsage {
    pub session_id: uuid::Uuid,
    #[serde(flatten)]
    pub owner: Owner,
    pub totals: Totals,
}

/// A group of sessions: one member, or one provider and model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRow {
    /// The member key, or `None` for sessions no member is recorded for.
    pub agent: Option<String>,
    /// The roles the sessions had (`lead`, `investigate`, ...).
    pub roles: Vec<String>,
    pub provider: String,
    pub model: Option<String>,
    /// Team task keys worked on.
    pub tasks: Vec<String>,
    pub sessions: u32,
    pub totals: Totals,
}

/// The usage of a set of disjoint sessions, total and grouped.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Breakdown {
    pub total: Totals,
    /// One row per member (and per provider when a member changed provider);
    /// sessions without a recorded member are grouped by role.
    pub members: Vec<UsageRow>,
    /// One row per provider and model.
    pub models: Vec<UsageRow>,
    pub sessions: Vec<SessionUsage>,
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_owned());
    }
}

fn group<K: Ord>(
    sessions: &[SessionUsage],
    key: impl Fn(&SessionUsage) -> K,
    by_member: bool,
) -> Vec<UsageRow> {
    let mut rows: BTreeMap<K, UsageRow> = BTreeMap::new();
    for s in sessions {
        let row = rows.entry(key(s)).or_insert_with(|| UsageRow {
            agent: if by_member { s.owner.agent.clone() } else { None },
            roles: Vec::new(),
            provider: s.owner.provider.clone(),
            model: s.owner.model.clone(),
            tasks: Vec::new(),
            sessions: 0,
            totals: Totals::default(),
        });
        push_unique(&mut row.roles, &s.owner.role);
        if let Some(t) = &s.owner.task {
            push_unique(&mut row.tasks, t);
        }
        if row.model != s.owner.model {
            // A member's sessions on different models: say so rather than pick one.
            row.model = Some("several models".into());
        }
        row.sessions += 1;
        row.totals.merge(&s.totals);
    }
    rows.into_values().collect()
}

/// Groups sessions (which must be disjoint: each counted once).
pub fn breakdown(sessions: Vec<SessionUsage>) -> Breakdown {
    let mut total = Totals::default();
    for s in &sessions {
        total.merge(&s.totals);
    }
    let members = group(
        &sessions,
        |s| match &s.owner.agent {
            Some(a) => (0, a.clone(), s.owner.provider.clone()),
            None => (1, s.owner.role.clone(), s.owner.provider.clone()),
        },
        true,
    );
    let models =
        group(&sessions, |s| (s.owner.provider.clone(), s.owner.model.clone().unwrap_or_default()), false);
    Breakdown { total, members, models, sessions }
}

pub(crate) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Members named one by one in [`budget_summary`]; the rest are summed.
const SUMMARY_MEMBERS: usize = 6;

/// The supervisor's budget section (ADR 0057): the mission's consumption against
/// its budget, what is measured and what is an estimate, consumption by member,
/// what is left, and whether the team waits for the user's approval. A few lines,
/// never the turns behind them.
pub fn budget_summary(
    total: &Totals,
    members: &[UsageRow],
    max_tokens: Option<u64>,
    max_cost_usd: Option<f64>,
    warn_percent: u64,
    spent: bool,
) -> String {
    let mut s = String::from(
        "## Budget\nSwitchyard enforces this team's budget; you cannot raise it. These are the whole mission's figures \
         from Switchyard's records: use them, and do not ask members for usage.\n",
    );
    let pct = |used: f64, max: f64| (used * 100.0 / max).floor() as u64;
    let mut warn = false;
    // Tokens: measured for every provider that reports them.
    let lower = total.turns_without_tokens > 0;
    let tokens = match total.token_coverage() {
        Coverage::None => "no agent turn has finished yet".to_owned(),
        Coverage::Unavailable => "no finished turn reported token counts".to_owned(),
        _ => format!(
            "{}{} measured{}",
            if lower { "at least " } else { "" },
            thousands(total.total_tokens),
            if lower {
                {
                    let n = total.turns_without_tokens;
                    format!(" ({n} {} no counts)", if n == 1 { "turn reported" } else { "turns reported" })
                }
            } else {
                String::new()
            }
        ),
    };
    let measured = matches!(total.token_coverage(), Coverage::Partial | Coverage::Measured);
    match max_tokens {
        Some(m) if m > 0 && !measured => {
            s.push_str(&format!("- Tokens: {tokens}; budget {}.", thousands(m)));
        }
        Some(m) if m > 0 => {
            let p = pct(total.total_tokens as f64, m as f64);
            warn |= p >= warn_percent;
            s.push_str(&format!(
                "- Tokens: {tokens} of {} ({p}%), {} left.",
                thousands(m),
                thousands(m.saturating_sub(total.total_tokens))
            ));
        }
        _ => s.push_str(&format!("- Tokens: {tokens}; no token budget.")),
    }
    if total.total_tokens > 0 {
        // ADR 0058: cache writes are their own category when reported; turns
        // that did not report them keep them inside "other input".
        let writes = match total.cache_write_tokens {
            Some(w) => format!("{} cache writes, ", thousands(w)),
            None => String::new(),
        };
        let other = if total.cache_write_tokens.is_some() && total.turns_without_cache_write == 0 {
            "uncached input"
        } else {
            "other input (may include cache writes)"
        };
        s.push_str(&format!(
            " Of these: {} {other}, {writes}{} cached input (context read again), {} output.",
            thousands(total.uncached_input_tokens()),
            thousands(total.cached_input_tokens),
            thousands(total.output_tokens)
        ));
    }
    s.push('\n');
    // Cost: an estimate, and only for providers that report one.
    let no_cost = if total.turns_without_cost > 0 {
        let n = total.turns_without_cost;
        format!(
            " {n} {} (Codex and Gemini report no cost) {} not in it, so it is a lower bound.",
            if n == 1 { "turn" } else { "turns" },
            if n == 1 { "is" } else { "are" }
        )
    } else {
        String::new()
    };
    match (max_cost_usd, total.estimated_cost_usd) {
        (Some(m), Some(c)) if m > 0.0 => {
            let p = pct(c, m);
            warn |= p >= warn_percent;
            s.push_str(&format!(
                "- Cost: ${c:.2} of ${m:.2} ({p}%), an API-price estimate of Claude's turns, ${:.2} left.{no_cost}\n",
                (m - c).max(0.0)
            ));
        }
        (Some(m), None) => s.push_str(&format!(
            "- Cost: budget ${m:.2}; no finished turn reported a cost estimate yet, so the token budget is the \
             one that applies.\n"
        )),
        (None, Some(c)) => s.push_str(&format!("- Cost: ${c:.2} (API-price estimate); no cost budget.{no_cost}\n")),
        _ => {}
    }
    // By member, largest first.
    let mut rows: Vec<&UsageRow> = members.iter().filter(|r| r.totals.turns > 0).collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.totals.total_tokens));
    if !rows.is_empty() {
        let name = |r: &UsageRow| r.agent.clone().unwrap_or_else(|| r.roles.join("/"));
        let one = |r: &UsageRow| {
            let t = &r.totals;
            let cost = match t.estimated_cost_usd {
                Some(c) => format!("${c:.2}"),
                None => "no cost reported".to_owned(),
            };
            let tokens = if t.turns_without_tokens >= t.turns {
                "token counts unavailable".to_owned()
            } else {
                format!(
                    "{}{} tokens",
                    if t.turns_without_tokens > 0 { "≥" } else { "" },
                    thousands(t.total_tokens)
                )
            };
            format!(
                "{} {tokens}, {cost} ({} {})",
                name(r),
                t.turns,
                if t.turns == 1 { "turn" } else { "turns" }
            )
        };
        let mut parts: Vec<String> = rows.iter().take(SUMMARY_MEMBERS).map(|r| one(r)).collect();
        if rows.len() > SUMMARY_MEMBERS {
            let rest: u64 = rows.iter().skip(SUMMARY_MEMBERS).map(|r| r.totals.total_tokens).sum();
            parts.push(format!("{} others {} tokens", rows.len() - SUMMARY_MEMBERS, thousands(rest)));
        }
        s.push_str(&format!("- By member: {}.\n", parts.join("; ")));
    }
    if spent {
        s.push_str(
            "- Spent: the budget is used up. No new work starts until the user raises it; a raise is the user's \
             decision alone.\n",
        );
    } else if warn {
        s.push_str(&format!(
            "- Warning: {warn_percent}% or more of a budget is used. Delegate only what the objective still needs, \
             narrow the scope, or finish with the accepted work. At 100% the team stops until the user raises it.\n"
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn done(total: u64, cost: Option<f64>) -> SessionEvent {
        SessionEvent::Completed {
            success: true,
            interrupted: false,
            tokens: Some(Tokens {
                input_tokens: total - 10,
                cached_input_tokens: 5,
                output_tokens: 10,
                total_tokens: total,
                ..Tokens::default()
            }),
            cost_usd: cost,
            requests: None,
        }
    }

    /// ADR 0058: old records carry no new categories (unavailable, never 0);
    /// an interrupted turn with observed requests counts its input side only,
    /// as a partial turn; reasoning is never added to the total.
    #[test]
    fn new_categories_are_additive_and_partial_turns_are_lower_bounds() {
        let old =
            json!({"input_tokens": 80, "cached_input_tokens": 60, "output_tokens": 20, "total_tokens": 100});
        let k = Tokens::from_usage(Some(&old)).unwrap();
        assert_eq!((k.cache_write_tokens, k.reasoning_tokens), (None, None));
        let new = json!({"input_tokens": 100, "cached_input_tokens": 60, "cache_write_tokens": 30,
            "output_tokens": 20, "reasoning_tokens": 15, "total_tokens": 120});
        let n = Tokens::from_usage(Some(&new)).unwrap();
        let req = Requests::from_value(Some(&json!({"requests": 3, "max_context_tokens": 50,
            "input_tokens": 100, "cached_input_tokens": 60, "cache_write_tokens": 30})))
        .unwrap();
        assert_eq!(Requests::from_value(None), None);
        let aborted = Requests::from_value(Some(&json!({"requests": 1, "max_context_tokens": 70,
            "input_tokens": 70, "cached_input_tokens": 40, "cache_write_tokens": 25})))
        .unwrap();
        let mut t = Totals::default();
        let turn = |tokens, requests, ended| Turn { ended, tokens, cost_usd: None, retry: false, requests };
        t.add(&turn(Some(k), None, Ended::Completed));
        t.add(&turn(Some(n), Some(req), Ended::Completed));
        t.add(&turn(None, Some(aborted), Ended::Interrupted));
        t.add(&turn(None, None, Ended::Interrupted));
        assert_eq!(t.total_tokens, 100 + 120 + 70, "the partial turn's input side, nothing for the unknown");
        assert_eq!(t.reasoning_tokens, Some(15));
        assert_eq!((t.cache_write_tokens, t.turns_without_cache_write), (Some(55), 2));
        assert_eq!((t.turns_partial, t.turns_without_tokens, t.turns_lacking_counts()), (1, 1, 2));
        assert_eq!((t.requests, t.turns_without_requests, t.max_context_tokens), (Some(4), 2, Some(70)));
        assert_eq!(t.unsuccessful_tokens, 70);
        assert_eq!(t.uncached_input_tokens(), 250 - 160 - 55);
        assert_eq!(t.token_coverage(), Coverage::Partial);
        let mut only_partial = Totals::default();
        only_partial.add(&turn(Some(n), None, Ended::Completed));
        only_partial.add(&turn(None, Some(aborted), Ended::Interrupted));
        assert_eq!(only_partial.token_coverage(), Coverage::Partial, "output of the aborted turn is missing");
        let mut merged = Totals::default();
        merged.merge(&t);
        merged.merge(&only_partial);
        assert_eq!(
            (merged.cache_write_tokens, merged.requests, merged.turns_partial),
            (Some(110), Some(5), 2)
        );
    }

    #[test]
    fn tokens_come_only_from_a_reported_total() {
        let u =
            json!({"input_tokens": 80, "cached_input_tokens": 60, "output_tokens": 20, "total_tokens": 100});
        assert_eq!(
            Tokens::from_usage(Some(&u)),
            Some(Tokens {
                input_tokens: 80,
                cached_input_tokens: 60,
                output_tokens: 20,
                total_tokens: 100,
                ..Tokens::default()
            })
        );
        assert_eq!(Tokens::from_usage(Some(&json!({"input_tokens": 5}))), None);
        assert_eq!(Tokens::from_usage(None), None);
    }

    #[test]
    fn every_way_a_turn_ends_is_counted_and_missing_usage_is_not_zero() {
        let events = vec![
            SessionEvent::Started,
            done(100, Some(0.5)),
            SessionEvent::Started,
            SessionEvent::Completed {
                success: false,
                interrupted: false,
                tokens: Some(Tokens { total_tokens: 40, ..Tokens::default() }),
                cost_usd: Some(0.1),
                requests: None,
            },
            SessionEvent::Started,
            SessionEvent::Completed {
                success: false,
                interrupted: true,
                tokens: None,
                cost_usd: None,
                requests: None,
            },
            SessionEvent::Started,
        ];
        let mut ended = turns(&events, false);
        mark_retries(&mut ended);
        let mut t = Totals::default();
        for x in &ended {
            t.add(x);
        }
        assert_eq!((t.turns, t.completed, t.failed, t.interrupted, t.unrecorded), (4, 1, 1, 1, 1));
        assert_eq!(t.retried, 2, "the turns after the failed and the interrupted one");
        assert_eq!(t.total_tokens, 140);
        assert_eq!(t.unsuccessful_tokens, 40);
        assert_eq!(t.turns_without_tokens, 2, "the interrupted and the unrecorded turn");
        assert_eq!(t.token_coverage(), Coverage::Partial);
        assert_eq!(t.estimated_cost_usd, Some(0.6));
        assert_eq!(t.turns_without_cost, 2);
        // The same session while live: the open turn is running, not missing.
        let live = turns(&events, true);
        assert_eq!(live.last().unwrap().ended, Ended::Running);
        let mut t = Totals::default();
        for x in &live {
            t.add(x);
        }
        assert_eq!((t.running, t.turns_without_tokens), (1, 1));
    }

    #[test]
    fn a_provider_without_counts_or_cost_is_unavailable_not_zero() {
        let mut t = Totals::default();
        assert_eq!(t.token_coverage(), Coverage::None);
        t.add(&Turn { ended: Ended::Completed, tokens: None, cost_usd: None, retry: false, requests: None });
        assert_eq!(t.token_coverage(), Coverage::Unavailable);
        assert_eq!(t.cost_coverage(), Coverage::Unavailable);
        assert_eq!(t.estimated_cost_usd, None, "no estimate is not $0");
        // Codex: tokens but never a cost.
        let mut c = Totals::default();
        c.add(&Turn {
            ended: Ended::Completed,
            tokens: Some(Tokens::default()),
            cost_usd: None,
            retry: false,
            requests: None,
        });
        assert_eq!((c.token_coverage(), c.cost_coverage()), (Coverage::Measured, Coverage::Unavailable));
    }

    #[test]
    fn groups_add_up_to_the_total_and_keep_unknown_members_apart() {
        let s = |agent: Option<&str>, role: &str, provider: &str, model: &str, tokens: u64| {
            let mut totals = Totals::default();
            totals.add(&Turn {
                ended: Ended::Completed,
                tokens: Some(Tokens { total_tokens: tokens, ..Tokens::default() }),
                cost_usd: None,
                retry: false,
                requests: None,
            });
            SessionUsage {
                session_id: uuid::Uuid::now_v7(),
                owner: Owner {
                    agent: agent.map(str::to_owned),
                    role: role.into(),
                    task: None,
                    provider: provider.into(),
                    model: Some(model.into()),
                },
                totals,
            }
        };
        let b = breakdown(vec![
            s(Some("lead"), "lead", "claude_code", "m1", 100),
            s(Some("lead"), "lead", "claude_code", "m1", 50),
            s(Some("analyst"), "investigate", "codex", "m2", 120),
            s(None, "check", "codex", "m2", 7),
        ]);
        assert_eq!(b.total.total_tokens, 277);
        let lead = b.members.iter().find(|r| r.agent.as_deref() == Some("lead")).unwrap();
        assert_eq!((lead.sessions, lead.totals.total_tokens), (2, 150));
        let check = b.members.iter().find(|r| r.agent.is_none()).unwrap();
        assert_eq!(check.roles, vec!["check".to_owned()]);
        assert_eq!(b.members.iter().map(|r| r.totals.total_tokens).sum::<u64>(), 277);
        assert_eq!(b.models.iter().map(|r| r.totals.total_tokens).sum::<u64>(), 277);
        assert_eq!(b.models.len(), 2);
    }

    fn row(agent: &str, provider: &str, tokens: Option<u64>, cost: Option<f64>, turns: u32) -> UsageRow {
        let mut t = Totals::default();
        for _ in 0..turns {
            t.add(&Turn {
                ended: Ended::Completed,
                tokens: tokens.map(|n| Tokens {
                    input_tokens: n / turns as u64 * 9 / 10,
                    cached_input_tokens: n / turns as u64 / 2,
                    output_tokens: n / turns as u64 / 10,
                    total_tokens: n / turns as u64,
                    ..Tokens::default()
                }),
                cost_usd: cost.map(|c| c / turns as f64),
                retry: false,
                requests: None,
            });
        }
        UsageRow {
            agent: Some(agent.into()),
            roles: vec![],
            provider: provider.into(),
            model: None,
            tasks: vec![],
            sessions: 1,
            totals: t,
        }
    }

    fn sum(rows: &[UsageRow]) -> Totals {
        let mut t = Totals::default();
        for r in rows {
            t.merge(&r.totals);
        }
        t
    }

    /// ADR 0057: a mixed team. Tokens count everyone, split into uncached,
    /// cached and output; the cost is Claude's estimate only and says so.
    #[test]
    fn the_budget_summary_counts_a_mixed_team_and_names_what_is_estimated() {
        let rows = vec![
            row("lead", "claude", Some(2_000_000), Some(4.0), 2),
            row("coder", "codex", Some(3_000_000), None, 3),
        ];
        let s = budget_summary(&sum(&rows), &rows, Some(10_000_000), Some(25.0), 80, false);
        assert!(s.starts_with("## Budget\n"), "{s}");
        assert!(s.contains("- Tokens: 5,000,000 measured of 10,000,000 (50%), 5,000,000 left."), "{s}");
        assert!(s.contains("Of these: 2,000,000 other input (may include cache writes), 2,500,000 cached input (context read again), 500,000 output."), "{s}");
        assert!(s.contains("- Cost: $4.00 of $25.00 (16%), an API-price estimate of Claude's turns, $21.00 left. 3 turns (Codex and Gemini report no cost) are not in it, so it is a lower bound."), "{s}");
        assert!(s.contains("- By member: coder 3,000,000 tokens, no cost reported (3 turns); lead 2,000,000 tokens, $4.00 (2 turns)."), "{s}");
        assert!(s.contains("do not ask members for usage"));
        assert!(!s.contains("Warning") && !s.contains("Spent"), "{s}");
        assert!(s.len() < 1_200, "compact: {}", s.len());
    }

    #[test]
    fn the_budget_summary_warns_at_the_threshold_and_says_when_it_is_spent() {
        let rows = vec![row("lead", "claude", Some(800), Some(1.0), 1)];
        let s = budget_summary(&sum(&rows), &rows, Some(1_000), Some(25.0), 80, false);
        assert!(s.contains("(80%), 200 left."), "{s}");
        assert!(s.contains("- Warning: 80% or more of a budget is used."), "{s}");
        // The cost alone can warn.
        let s = budget_summary(&sum(&rows), &rows, Some(1_000_000), Some(1.2), 80, false);
        assert!(s.contains("- Cost: $1.00 of $1.20 (83%)") && s.contains("- Warning:"), "{s}");
        let s = budget_summary(&sum(&rows), &rows, Some(800), Some(25.0), 80, true);
        assert!(s.contains("(100%), 0 left.") && s.contains("- Spent: the budget is used up."), "{s}");
        assert!(!s.contains("- Warning"), "{s}");
    }

    /// Missing figures are named, never shown as 0 or as a percentage.
    #[test]
    fn the_budget_summary_names_unavailable_and_partial_usage() {
        let none = budget_summary(&Totals::default(), &[], Some(1_000), Some(5.0), 80, false);
        assert!(none.contains("- Tokens: no agent turn has finished yet; budget 1,000."), "{none}");
        assert!(none.contains("no finished turn reported a cost estimate yet"), "{none}");
        let gemini = vec![row("coder", "gemini", None, None, 2)];
        let s = budget_summary(&sum(&gemini), &gemini, Some(1_000), Some(5.0), 80, false);
        assert!(s.contains("- Tokens: no finished turn reported token counts; budget 1,000."), "{s}");
        assert!(!s.contains("(0%)") && !s.contains("$0.00"), "{s}");
        let mut mixed = vec![row("lead", "claude", Some(500), Some(0.5), 1)];
        mixed.extend(gemini);
        let s = budget_summary(&sum(&mixed), &mixed, Some(1_000), None, 80, false);
        assert!(
            s.contains("- Tokens: at least 500 measured (2 turns reported no counts) of 1,000 (50%)"),
            "{s}"
        );
        assert!(s.contains("coder token counts unavailable, no cost reported (2 turns)"), "{s}");
    }

    #[test]
    fn the_budget_summary_lists_the_largest_members_and_sums_the_rest() {
        let rows: Vec<UsageRow> =
            (1..=9).map(|i| row(&format!("m{i}"), "claude", Some(i * 100), Some(0.1), 1)).collect();
        let s = budget_summary(&sum(&rows), &rows, None, None, 80, false);
        assert!(s.contains("- By member: m9 900 tokens"), "{s}");
        assert!(s.contains("; 3 others 600 tokens."), "{s}");
        assert!(s.contains("no token budget"), "{s}");
    }
}
