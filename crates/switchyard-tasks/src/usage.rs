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
    pub output_tokens: u64,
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
            output_tokens: n("output_tokens").unwrap_or(0),
        })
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
    Completed { success: bool, interrupted: bool, tokens: Option<Tokens>, cost_usd: Option<f64> },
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
            SessionEvent::Completed { success, interrupted, tokens, cost_usd } => {
                open = open.saturating_sub(1);
                let ended = match (success, interrupted) {
                    (_, true) => Ended::Interrupted,
                    (true, false) => Ended::Completed,
                    (false, false) => Ended::Failed,
                };
                out.push(Turn { ended, tokens: *tokens, cost_usd: *cost_usd, retry: false });
            }
        }
    }
    let rest = if live { Ended::Running } else { Ended::Unrecorded };
    out.extend((0..open).map(|_| Turn { ended: rest, tokens: None, cost_usd: None, retry: false }));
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
        match t.tokens {
            Some(k) => {
                self.input_tokens += k.input_tokens;
                self.cached_input_tokens += k.cached_input_tokens;
                self.output_tokens += k.output_tokens;
                self.total_tokens += k.total_tokens;
                if matches!(t.ended, Ended::Failed | Ended::Interrupted) {
                    self.unsuccessful_tokens += k.total_tokens;
                }
                if t.retry {
                    self.retried_tokens += k.total_tokens;
                }
            }
            None => self.turns_without_tokens += 1,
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
    }

    /// Turns that ended (all but the running ones).
    pub fn ended(&self) -> u32 {
        self.turns - self.running
    }

    pub fn token_coverage(&self) -> Coverage {
        coverage(self.ended(), self.turns_without_tokens)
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

/// The one line a supervisor gets about usage and its budget: no history,
/// no per-turn detail.
pub fn budget_line(t: &Totals, max_tokens: Option<u64>, max_cost_usd: Option<f64>) -> String {
    let mut s = format!(
        "Usage so far: {} tokens measured in {} finished agent turns",
        thousands(t.total_tokens),
        t.ended()
    );
    if t.turns_without_tokens > 0 {
        let n = t.turns_without_tokens;
        s.push_str(&format!(
            " ({n} {} no token counts, so this is a lower bound)",
            if n == 1 { "turn reported" } else { "turns reported" }
        ));
    }
    s.push('.');
    if let Some(m) = max_tokens {
        s.push_str(&format!(
            " Token limit {}: {} left.",
            thousands(m),
            thousands(m.saturating_sub(t.total_tokens))
        ));
    }
    if let Some(m) = max_cost_usd {
        match t.estimated_cost_usd {
            Some(c) => s.push_str(&format!(
                " Cost limit ${m:.2}, counted on API-price estimates where the CLI reports one: ${c:.2} so far."
            )),
            None => s.push_str(&format!(
                " Cost limit ${m:.2}: no turn reported a cost estimate, so it cannot be checked yet."
            )),
        }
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
            }),
            cost_usd: cost,
        }
    }

    #[test]
    fn tokens_come_only_from_a_reported_total() {
        let u =
            json!({"input_tokens": 80, "cached_input_tokens": 60, "output_tokens": 20, "total_tokens": 100});
        assert_eq!(
            Tokens::from_usage(Some(&u)),
            Some(Tokens { input_tokens: 80, cached_input_tokens: 60, output_tokens: 20, total_tokens: 100 })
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
            },
            SessionEvent::Started,
            SessionEvent::Completed { success: false, interrupted: true, tokens: None, cost_usd: None },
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
        t.add(&Turn { ended: Ended::Completed, tokens: None, cost_usd: None, retry: false });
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

    #[test]
    fn the_supervisors_line_is_short_and_says_what_is_a_lower_bound() {
        let mut t = Totals::default();
        t.add(&Turn {
            ended: Ended::Completed,
            tokens: Some(Tokens { total_tokens: 123_456, ..Tokens::default() }),
            cost_usd: Some(1.234),
            retry: false,
        });
        t.add(&Turn { ended: Ended::Failed, tokens: None, cost_usd: None, retry: false });
        let line = budget_line(&t, Some(500_000), Some(5.0));
        assert_eq!(
            line,
            "Usage so far: 123,456 tokens measured in 2 finished agent turns (1 turn reported no token counts, so this \
             is a lower bound). Token limit 500,000: 376,544 left. Cost limit $5.00, counted on API-price \
             estimates where the CLI reports one: $1.23 so far."
        );
        assert!(line.len() < 400);
        // Codex or Gemini only: no estimate is not $0.
        let mut codex = Totals::default();
        codex.add(&Turn {
            ended: Ended::Completed,
            tokens: Some(Tokens::default()),
            cost_usd: None,
            retry: false,
        });
        let line = budget_line(&codex, None, Some(5.0));
        assert!(
            line.ends_with(
                "Cost limit $5.00: no turn reported a cost estimate, so it cannot be checked yet."
            ),
            "{line}"
        );
        assert!(!line.contains("$0"));
    }
}
