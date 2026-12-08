//! Dynamic agent organizations (ADR 0035), as a pure decision function.
//!
//! An organization is created for one objective (a root task). It holds
//! **agents** (supervisors and specialists, in a tree of reporting lines with
//! no fixed depth) and **organization tasks** (the root objective, coordination
//! tasks owned by supervisors, and work owned by specialists). The runtime
//! (provider sessions) is Core's: this module only decides who works or
//! supervises next, and what a supervisor's directive changes.
//!
//! Three things stay separate:
//! * the organization ([`Agent`]: identity, capabilities, responsibility,
//!   scope, reporting line, provider/model),
//! * the task graph ([`OrgTask`], each work or coordination task backed by an
//!   M6 task, with dependencies and acceptance criteria),
//! * the runtime ([`Activity`]: at most one session at a time per
//!   organization workspace, chosen by Core).
//!
//! Core stores an [`OrgState`], turns events into an [`Input`], calls
//! [`decide`], commits the new state together with its journal events, new
//! subtasks and context entries, and only then performs the [`Action`].
//! Nothing here performs I/O or knows a provider.

pub mod digest;
mod directive;
pub mod goal;
pub mod intervene;
pub mod recovery;
mod render;
pub mod status;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use directive::{
    AgentRequest, Assessment, ContextNote, Directive, DirectiveError, EscalateTo, Escalation, FENCE,
    MAX_DIRECTIVE_BYTES, MAX_REF_LINES, MAX_REFS, TaskRequest, Verdict, directive_block, parse_directive,
    parse_ref, parse_reply, valid_key, valid_scope,
};
pub use render::{
    BRIEFING_DIR, BRIEFING_GITIGNORE, CONTEXT_FILE, ContextEntry, EarlierTeam, KNOWLEDGE_FILE,
    KNOWLEDGE_TEAMS, MAX_KNOWLEDGE_BYTES, OBJECTIVE_FILE, OrgBrief, context_file, current, knowledge_file,
    objective_file, render_supervisor, scope_tasks, supervisor_marker, worker_brief, worker_context_index,
};

use crate::model::{ReviewResult, Role, TaskKind};
use crate::setback::{MAX_AUTO_RETRIES, Setback};

pub const DEFINITION: &str = "organization";
pub const VERSION: u32 = 1;
/// Turns a supervisor may retry after an invalid directive before a person decides.
pub const MAX_REPAIRS: u32 = 2;
/// Key of the root objective task and of the first supervisor.
pub const ROOT: &str = "objective";
pub const LEAD: &str = "lead";

macro_rules! snake_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $s:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($(#[$vmeta])* $variant),+ }
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $s),+ } }
            pub fn parse(s: &str) -> Option<Self> { match s { $($s => Some(Self::$variant),)+ _ => None } }
        }
    };
}

snake_enum!(
    /// Whether an agent supervises others or does the work itself.
    AgentKind { Supervisor => "supervisor", Specialist => "specialist" }
);

snake_enum!(
    /// What an organization task is. Only `coordination` is owned by a
    /// supervisor; everything else is executed by a specialist.
    WorkKind {
        Coordination => "coordination",
        Implementation => "implementation",
        Investigation => "investigation",
        Documentation => "documentation",
        Testing => "testing",
        Review => "review",
    }
);

impl WorkKind {
    /// The M6 assignment role a specialist runs this work as (`None`: coordination).
    pub fn role(self) -> Option<Role> {
        match self {
            Self::Coordination => None,
            Self::Investigation => Some(Role::Investigate),
            Self::Implementation | Self::Documentation | Self::Testing => Some(Role::Implement),
            Self::Review => Some(Role::Review),
        }
    }

    /// The M6 task kind of the backing task.
    pub fn task_kind(self) -> TaskKind {
        match self {
            Self::Investigation => TaskKind::Investigation,
            Self::Implementation | Self::Testing => TaskKind::Implementation,
            Self::Documentation | Self::Review | Self::Coordination => TaskKind::General,
        }
    }

    /// Whether the work may change files (and so has a scope to stay in).
    pub fn changes_files(self) -> bool {
        matches!(self.role(), Some(Role::Implement | Role::Investigate))
    }
}

snake_enum!(
    AgentStatus {
        /// Waiting for work.
        Idle => "idle",
        /// Its session is running (a work turn or a supervision turn).
        Active => "active",
        /// Everything it owned is finished.
        Done => "done",
    }
);

snake_enum!(
    TaskState {
        /// A coordination task its supervisor has not broken down yet.
        Planning => "planning",
        /// A coordination task whose subtasks are under way.
        Delegated => "delegated",
        /// Work waiting for its dependencies.
        Waiting => "waiting",
        Ready => "ready",
        Working => "working",
        /// Work reported (or ended); its supervisor reviews it next.
        Reported => "reported",
        /// New work outside the agreed scope: it waits for the user (ADR 0046).
        Proposed => "proposed",
        Accepted => "accepted",
        Cancelled => "cancelled",
    }
);

impl TaskState {
    pub fn is_final(self) -> bool {
        matches!(self, Self::Accepted | Self::Cancelled)
    }
}

snake_enum!(
    OrgStatus {
        Running => "running",
        /// A person decides: an escalation, a limit, or nothing can run.
        Waiting => "waiting",
        Paused => "paused",
        /// The lead reported the objective finished; delivery follows.
        Done => "done",
        Cancelled => "cancelled",
    }
);

snake_enum!(
    /// What an entry of the shared engineering context is.
    ContextKind {
        Objective => "objective",
        Criterion => "criterion",
        Decision => "decision",
        Finding => "finding",
        Risk => "risk",
        Instruction => "instruction",
        Deliverable => "deliverable",
        Progress => "progress",
        Disagreement => "disagreement",
        Observation => "observation",
        Escalation => "escalation",
    }
);

snake_enum!(
    /// How much an entry can be relied on.
    ContextStatus {
        /// Established by Switchyard itself (from Git, the journal, the user).
        Verified => "verified",
        /// Stated by an agent; not checked.
        Claim => "claim",
        /// Suggested, not decided.
        Proposal => "proposal",
        /// Decided by a supervisor within its authority.
        Decided => "decided",
        /// Replaced by a later entry.
        Superseded => "superseded",
    }
);

/// Operational limits (configurable per project; Core rejects values the
/// runtime cannot honour). They bound the organization, not the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    /// Levels of reporting below the user (the lead is depth 1).
    pub max_depth: u32,
    pub max_agents: u32,
    /// Organization tasks, the objective included.
    pub max_tasks: u32,
    /// Sessions running at the same time. The runtime supports 1 per
    /// organization workspace (ADR 0036).
    pub max_concurrent_sessions: u32,
    /// Correction rounds per task.
    pub max_corrections: u32,
    /// Automatic retries of a work turn that failed or had no usable report.
    pub max_retries: u32,
    /// Supervision turns in total.
    pub max_supervision_turns: u32,
    /// Wall-clock minutes from the start.
    pub max_minutes: u32,
    /// Spend, where the provider reports cost.
    pub max_cost_usd: Option<f64>,
    /// Tokens, where the provider reports usage.
    pub max_tokens: Option<u64>,
    /// Work turns on one task before the user is asked (ADR 0046).
    pub max_task_turns: u32,
    /// Supervision turns in a row without accepted work before the user is asked.
    pub max_turns_without_progress: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: 3,
            max_agents: 6,
            max_tasks: 12,
            max_concurrent_sessions: 1,
            max_corrections: 2,
            max_retries: 1,
            max_supervision_turns: 30,
            max_minutes: 240,
            max_cost_usd: None,
            max_tokens: None,
            max_task_turns: 3,
            max_turns_without_progress: 8,
        }
    }
}

/// The default mission budget (ADR 0057), from the journal of every team run before
/// it: completed missions used at most $18.17 and 2.64M tokens, runaway ones 10.8M
/// to 86M tokens and up to $71. A team started without a budget of its own gets
/// these. Cost bounds Claude's turns (the only provider that reports a cost estimate);
/// tokens bound every provider.
pub const DEFAULT_MAX_COST_USD: f64 = 25.0;
pub const DEFAULT_MAX_TOKENS: u64 = 10_000_000;
/// At this share of either budget the lead and the user are warned once.
pub const BUDGET_WARN_PERCENT: u64 = 80;

impl Limits {
    /// The limits a new team starts with: a missing budget becomes the default,
    /// so no team runs without one (ADR 0057).
    #[must_use]
    pub fn with_default_budget(mut self) -> Self {
        self.max_cost_usd.get_or_insert(DEFAULT_MAX_COST_USD);
        self.max_tokens.get_or_insert(DEFAULT_MAX_TOKENS);
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        let range = |name: &str, v: u32, lo: u32, hi: u32| {
            if (lo..=hi).contains(&v) { Ok(()) } else { Err(format!("{name} must be between {lo} and {hi}")) }
        };
        range("max_depth", self.max_depth, 1, 8)?;
        range("max_agents", self.max_agents, 1, 32)?;
        range("max_tasks", self.max_tasks, 2, 64)?;
        range("max_corrections", self.max_corrections, 0, 10)?;
        range("max_retries", self.max_retries, 0, 5)?;
        range("max_supervision_turns", self.max_supervision_turns, 1, 200)?;
        range("max_minutes", self.max_minutes, 1, 24 * 60)?;
        range("max_task_turns", self.max_task_turns, 1, 20)?;
        range("max_turns_without_progress", self.max_turns_without_progress, 1, 100)?;
        if self.max_concurrent_sessions != 1 {
            return Err("max_concurrent_sessions must be 1: an organization works in one workspace, and a \
                        workspace runs one session at a time"
                .into());
        }
        if self.max_cost_usd.is_some_and(|c| !(c > 0.0 && c.is_finite())) {
            return Err("max_cost_usd must be positive".into());
        }
        if self.max_tokens == Some(0) {
            return Err("max_tokens must be positive".into());
        }
        Ok(())
    }
}

/// A provider/model Core selected for an agent, with its reasons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selected {
    pub provider: String,
    pub model: Option<String>,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    /// Core-assigned identity (stable across restarts and replacements).
    pub id: Uuid,
    pub key: String,
    pub title: String,
    pub kind: AgentKind,
    /// `None` only for the lead (reports to the user).
    pub reports_to: Option<String>,
    pub responsibility: String,
    pub scope: Vec<String>,
    pub capabilities: Vec<String>,
    pub provider: String,
    pub model: Option<String>,
    pub selection: String,
    pub status: AgentStatus,
    /// `user`, `core` or the key of the supervisor that added it.
    pub created_by: String,
    pub depth: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgTask {
    pub key: String,
    /// The backing M6 task (set by Core when it creates it).
    pub task_id: Option<Uuid>,
    pub title: String,
    pub description: Option<String>,
    pub work: WorkKind,
    /// Coordination task this belongs to (`None` for the objective).
    pub parent: Option<String>,
    pub owner: String,
    pub scope: Vec<String>,
    pub acceptance: Vec<String>,
    pub depends_on: Vec<String>,
    pub state: TaskState,
    pub corrections: u32,
    pub attempts: u32,
    /// Work turns started on this task (the loop guard, ADR 0046).
    #[serde(default)]
    pub turns: u32,
    /// Retries the user approved (ADR 0055), at most `intervene::MAX_RETRIES_PER_TASK`.
    #[serde(default)]
    pub retries: u32,
    /// A coordination area added after the plan was agreed: its own breakdown
    /// is not agreed scope (its implementation work needs `continues` or the
    /// user's approval).
    #[serde(default)]
    pub late: bool,
    /// Supervisor instructions for the owner's next turn.
    pub instructions: Vec<String>,
    /// The instructions of the turn that runs now (shown in its context).
    #[serde(default)]
    pub current_instructions: Vec<String>,
    /// Code its supervisor named for the owner (directive `refs`, the latest
    /// given): Core puts it in the owner's context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    /// Its supervisor let Core accept a clean report without a supervision
    /// turn (directive `auto_accept`; [`auto_accepts`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_accept: bool,
    /// Core already sent a turn that only described the work back to its owner
    /// once ([`plan_only`]); the next such report goes to the supervisor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sent_back: bool,
    /// The latest report or acceptance summary.
    pub summary: Option<String>,
    pub created_by: String,
    /// How the last work turn on this task ended (ADR 0052).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn: Option<digest::TurnEnd>,
}

/// What Core verified about a work turn (from Git and its own records,
/// never from the agent).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Evidence {
    /// Workspace files that differ from the start of the organization.
    pub changed_files: Vec<String>,
    /// Of those, files outside the task's scope (and not owned by accepted work).
    pub outside_scope: Vec<String>,
    /// The turn's own commands and acceptance claims, for an `auto_accept` task
    /// only (Core's command ledger and its copy of the report).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Box<TurnChecks>>,
}

/// What Core recorded of a work turn's commands (ADR 0051 ledger: a command's
/// result only from its recorded end), and what its report claims.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TurnChecks {
    /// Shell commands with a recorded end.
    pub ran: u32,
    /// Commands that failed or exited non-zero.
    pub failed: Vec<String>,
    /// Commands without a recorded end.
    pub unfinished: u32,
    /// The report claims every acceptance criterion met (a claim).
    pub criteria_met: bool,
    /// File changes (write, edit, patch) the turn's tools completed.
    #[serde(default)]
    pub changes: u32,
}

/// Whether the first reported turn of implementation work only described it
/// (ADR 0063): Core recorded no completed file change and no command in it. Such a turn goes
/// back to its owner once, with "do the work now", instead of costing a
/// supervision turn. Its claims are not judged; only Core's record counts.
pub fn plan_only(t: &OrgTask, outcome: &WorkerOutcome, evidence: &Evidence) -> bool {
    // Only a first turn: a turn after a correction, a retry or a restart is the
    // supervisor's to judge (nothing to change may be its answer).
    !t.sent_back
        && t.turns <= 1
        && t.corrections == 0
        && t.attempts == 0
        && t.work.role() == Some(Role::Implement)
        && matches!(outcome, WorkerOutcome::Delivered { .. })
        && evidence.checks.as_ref().is_some_and(|c| c.ran == 0 && c.unfinished == 0 && c.changes == 0)
}

/// Whether Core accepts a reported `auto_accept` task by itself: a complete
/// delivery, nothing changed outside its scope, commands run with none failed
/// or unfinished, and every acceptance criterion claimed met. Anything else goes
/// to the supervisor.
pub fn auto_accepts(
    t: &OrgTask,
    outcome: &WorkerOutcome,
    evidence: &Evidence,
    report_incomplete: bool,
) -> bool {
    t.auto_accept
        && !matches!(t.work, WorkKind::Coordination | WorkKind::Review)
        && matches!(outcome, WorkerOutcome::Delivered { .. })
        && !report_incomplete
        && evidence.outside_scope.is_empty()
        && evidence
            .checks
            .as_ref()
            .is_some_and(|c| c.ran > 0 && c.failed.is_empty() && c.unfinished == 0 && c.criteria_met)
}

/// How a work turn ended, from Core's records of the assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum WorkerOutcome {
    /// Implementation or findings reported.
    Delivered {
        summary: String,
    },
    Reviewed {
        result: ReviewResult,
        summary: String,
    },
    /// The specialist disagrees or proposes another approach (a `proposal` report).
    Challenge {
        summary: String,
        details: Option<String>,
    },
    Blocker {
        summary: String,
    },
    Question {
        summary: String,
    },
    /// No usable report, a failed session, or a turn ended without a report.
    Failed {
        reason: String,
    },
    /// The turn failed before the agent could report (its provider's usage
    /// limit, an API error, an outage): not a round of work on the task, so it
    /// never counts toward the loop guard. A repeat marks the provider out.
    TurnFailed {
        reason: String,
        /// What the provider said (ADR 0049), when Core read it from the journal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        setback: Option<Setback>,
    },
    /// Core interrupted the turn (an observation); the supervisor reviews it.
    Interrupted {
        reason: String,
    },
}

impl WorkerOutcome {
    pub fn summary(&self) -> &str {
        match self {
            Self::Delivered { summary }
            | Self::Reviewed { summary, .. }
            | Self::Challenge { summary, .. }
            | Self::Blocker { summary }
            | Self::Question { summary } => summary,
            Self::Failed { reason } | Self::TurnFailed { reason, .. } | Self::Interrupted { reason } => {
                reason
            }
        }
    }
}

/// Something Core noticed while a specialist worked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Observation {
    /// The specialist started (or asked) to change files outside its scope.
    OutsideScope { paths: Vec<String> },
    /// Several tool operations failed in one turn.
    RepeatedFailures { count: u32 },
}

impl Observation {
    pub fn describe(&self) -> String {
        match self {
            Self::OutsideScope { paths } => {
                format!("started to change files outside its assigned scope: {}", paths.join(", "))
            }
            Self::RepeatedFailures { count } => format!("had {count} failed tool operations in one turn"),
        }
    }
}

/// One thing a supervisor is asked to look at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum CheckpointItem {
    /// Break the coordination task down.
    Plan,
    /// Work in the supervisor's scope reported.
    Reported { task: String, outcome: WorkerOutcome, evidence: Evidence },
    /// Core observed something during a work turn (and interrupted it).
    Observed { task: String, text: String },
    /// A subordinate supervisor escalated.
    Escalated { from: String, question: String },
    /// The user answered this supervisor's escalation. `question` is what it
    /// asked (ADR 0059: a fresh supervision session does not remember it).
    Answer {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<String>,
    },
    /// Its last directive was rejected. `directive` is the rejected block's JSON
    /// as the supervisor sent it (redacted), so a fresh session can correct it
    /// instead of redoing the turn's work; absent in state saved before it.
    Rejected {
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directive: Option<String>,
    },
    /// Its turn in `session` ended before a directive from it was accepted
    /// (interrupted, its session ended or failed, the provider refused it). Core
    /// shows its record of that turn ([`recovery`]) so a fresh session continues
    /// the work; `earlier` counts older such turns dropped (at most
    /// [`recovery::MAX_UNFINISHED`] are kept).
    Unfinished {
        session: Uuid,
        why: String,
        #[serde(default, skip_serializing_if = "is_zero")]
        earlier: u32,
    },
    /// Its own supervisor sent its finished scope back with instructions.
    Instruction { from: String, text: String },
    /// Every subtask of the coordination task is accepted or cancelled.
    ChildrenFinished,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub supervisor: String,
    /// The coordination task the supervision is about.
    pub task: String,
    pub items: Vec<CheckpointItem>,
}

/// What runs now. One session at a time per organization.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Activity {
    #[default]
    Idle,
    Supervising {
        checkpoint: Checkpoint,
    },
    Working {
        task: String,
        agent: String,
        interrupting: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrgState {
    pub status: OrgStatus,
    pub reason: Option<String>,
    pub limits: Limits,
    pub agents: Vec<Agent>,
    pub tasks: Vec<OrgTask>,
    pub queue: Vec<Checkpoint>,
    pub activity: Activity,
    /// Invalid directives in a row from the current supervisor.
    pub repairs: u32,
    pub supervision_turns: u32,
    pub started_at_ms: i64,
    /// The budget figures (ADR 0053): the measured tokens and the API-price
    /// estimate of every turn of the team's sessions, set by Core from the
    /// journal before every decision ([`OrgState::set_usage`]). Turns without
    /// counts are in `usage`, never added as 0.
    pub cost_usd: f64,
    pub tokens: u64,
    /// The whole account behind `tokens` and `cost_usd`.
    #[serde(default)]
    pub usage: crate::usage::Totals,
    /// Changes of this team's budget by the user (ADR 0057): a change names the
    /// revision it replaces, so a stale request cannot raise it.
    #[serde(default)]
    pub budget_revision: u32,
    /// The budget revision the 80% warning was given for (once per revision).
    #[serde(default)]
    pub budget_warned: Option<u32>,
    /// Every supervisor session the team ran, with its supervisor's key (the
    /// usage attribution; `sessions` keeps only the current one per supervisor).
    #[serde(default)]
    pub supervisor_sessions: BTreeMap<Uuid, String>,
    /// The supervisor whose escalation waits for the user's answer.
    pub question_from: Option<String>,
    /// That escalation's question, handed back with the answer.
    #[serde(default)]
    pub open_question: Option<String>,
    pub final_summary: Option<String>,
    /// Runtime bookkeeping (Core): each supervisor's latest session (a fresh
    /// one every supervision turn, ADR 0059).
    #[serde(default)]
    pub sessions: BTreeMap<String, Uuid>,
    /// Journal position before the current supervision turn's prompt.
    #[serde(default)]
    pub turn_after_seq: i64,
    /// The running supervision turn's session, once Core started it: a turn that
    /// ends without an accepted directive becomes [`CheckpointItem::Unfinished`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervising_session: Option<Uuid>,
    /// Waiting tasks whose supervisor was told they depend on cancelled
    /// work (told once each; after that the user decides).
    #[serde(default)]
    pub dead_ends_reported: Vec<String>,
    /// The first plan was made: later new work must continue a task or wait
    /// for the user's approval (ADR 0046).
    #[serde(default)]
    pub scope_agreed: bool,
    /// Supervision turns since work was last accepted (the loop guard).
    #[serde(default)]
    pub turns_since_progress: u32,
    /// Supervision turns the user granted beyond `limits.max_supervision_turns`
    /// by resuming (or messaging the lead) at a spent budget: each grants a
    /// fresh batch, like Resume's fresh wall-clock budget.
    #[serde(default)]
    pub supervision_turns_granted: u32,
    /// The latest goal check (ADR 0046, stage 2).
    #[serde(default)]
    pub goal: Option<goal::GoalReport>,
    /// Work was accepted since the last goal check.
    #[serde(default)]
    pub goal_due: bool,
    #[serde(default)]
    pub last_goal_check_ms: i64,
    /// Supervision turns in a row that failed without a directive.
    #[serde(default)]
    pub supervision_failures: u32,
    /// Providers whose turns failed before doing anything, by provider: Core
    /// starts no work on them until `OUTAGE_MS` passed or one of their turns
    /// succeeds, and does not choose them for new agents. The lead sees them.
    #[serde(default)]
    pub unavailable: BTreeMap<String, Outage>,
    /// While the team waits for a provider to come back (ADR 0049): when it
    /// continues by itself (Core's periodic `Tick`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_at_ms: Option<i64>,
    /// Continuations after such a wait in a row, without a turn that ran.
    #[serde(default)]
    pub auto_resumes: u32,
    /// Interventions (ADR 0055): every open one and the latest settled ones.
    #[serde(default)]
    pub interventions: Vec<intervene::Intervention>,
    /// The last intervention id given.
    #[serde(default)]
    pub intervention_seq: u32,
}

/// A provider that could not run a turn (a usage limit, an outage).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outage {
    pub reason: String,
    pub since_ms: i64,
    /// When the provider said it is back (its limit's reset), or Core's
    /// default wait for the kind of failure (ADR 0049). Without it the outage
    /// lasts `OUTAGE_MS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
}

/// The start of the wait reason while only proposed interventions wait (ADR 0055).
const INTERVENTIONS_WAIT: &str = "Proposed interventions wait for your decision";

/// How long a provider counts as out after its turns failed before starting.
pub const OUTAGE_MS: i64 = 60 * 60 * 1000;

impl OrgState {
    /// `provider`'s recorded outage, if it is still current at `now_ms`.
    pub fn outage(&self, provider: &str, now_ms: i64) -> Option<&Outage> {
        self.unavailable.get(provider).filter(|o| match o.until_ms {
            Some(until) => now_ms < until,
            None => now_ms - o.since_ms < OUTAGE_MS,
        })
    }

    /// When `provider` is back, if it is out for a limit that clears by a
    /// known time: work for it waits instead of going elsewhere.
    pub fn held_until(&self, provider: &str, now_ms: i64) -> Option<i64> {
        self.outage(provider, now_ms).and_then(|o| o.until_ms)
    }

    /// When the agent's provider is back, if the agent's work must wait for it.
    fn agent_held_until(&self, agent: &str, now_ms: i64) -> Option<i64> {
        provider_of(self, agent).and_then(|p| self.held_until(&p, now_ms))
    }
}

/// An entry for the shared context, written by Core with the decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewContext {
    pub kind: ContextKind,
    pub status: ContextStatus,
    pub text: String,
    pub task: Option<String>,
    pub agent: Option<String>,
    /// `core`, `user`, `diagnostician` (ADR 0050) or `agent:<key>`.
    pub source: String,
    pub supersedes: Option<i64>,
}

/// Something that happened, as the organization sees it.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// Create the organization: the objective owned by the lead supervisor.
    Start {
        objective: Box<OrgTask>,
        lead: Box<Agent>,
        now_ms: i64,
    },
    /// A supervision turn ended. `selections` holds Core's provider/model
    /// choice (or refusal) for every agent the directive requests.
    Supervised {
        agent: String,
        directive: Result<Directive, String>,
        /// The directive block's JSON as sent (redacted by Core), kept with a
        /// rejection only.
        block: Option<String>,
        selections: BTreeMap<String, Result<Selected, String>>,
        new_ids: BTreeMap<String, Uuid>,
        now_ms: i64,
    },
    /// A supervision turn failed without a directive (its provider's usage
    /// limit, an API error): not a badly written directive. Retried within
    /// `max_retries`, then the user is told the cause.
    SupervisionFailed {
        agent: String,
        reason: String,
        now_ms: i64,
        /// What the provider said (ADR 0049), when Core read it from the journal.
        setback: Option<Setback>,
    },
    /// A work turn ended.
    Worked {
        task: String,
        outcome: WorkerOutcome,
        evidence: Evidence,
        /// Whether the turn's stored report has [`digest::report_gaps`] (Core
        /// reads it from its record); only the report state shows it.
        report_incomplete: bool,
        now_ms: i64,
    },
    /// Core noticed something during a work turn.
    Observed {
        task: String,
        observation: Observation,
    },
    /// The running session ended without a result (a restart, a crash).
    Interrupted {
        reason: String,
    },
    Tick {
        now_ms: i64,
    },
    Pause,
    Resume {
        now_ms: i64,
    },
    /// A Resume that applies only to a waiting team, never a paused one (the
    /// diagnostician's automatic remedy, ADR 0058: Pause outranks it).
    ResumeWaiting {
        now_ms: i64,
    },
    Cancel {
        reason: String,
    },
    Answer {
        text: String,
        now_ms: i64,
    },
    /// Limits changed (the user raised them in the project settings).
    /// The project's limits changed. A running team takes the new limits but
    /// keeps its own budget: only `SetBudget` changes that (ADR 0057).
    SetLimits(Limits),
    /// The user changes this team's budget (ADR 0057). `None` keeps a value;
    /// a budget is never removed. Refused unless `expected_revision` is the
    /// current one. A team waiting at its spent budget continues when the new
    /// budget is no longer spent.
    SetBudget {
        max_cost_usd: Option<f64>,
        max_tokens: Option<u64>,
        expected_revision: u32,
        now_ms: i64,
    },
    /// Delivery sent the finished objective back (a failed validation, a
    /// blocker): the lead supervisor continues with the user's note.
    Reopen {
        text: String,
        now_ms: i64,
    },
    /// The user cancelled one of the organization's tasks outside it (its M6
    /// task was cancelled or failed): it and what is open under it are
    /// cancelled, and its supervisor decides what happens next.
    TaskClosed {
        task: String,
        status: String,
        now_ms: i64,
    },
    /// The independent goal check's verdict (ADR 0046, stage 2).
    GoalChecked {
        report: goal::GoalReport,
        now_ms: i64,
    },
    /// The user approves or declines work proposed outside the agreed scope (ADR 0046).
    ScopeDecision {
        key: String,
        approve: bool,
        now_ms: i64,
    },
    /// Switchyard's watchdog (ADR 0045) found the team stuck (its resumes
    /// keep stopping at the same place): the lead decides how to continue.
    Nudge {
        text: String,
        now_ms: i64,
    },
    /// Switchyard's diagnostician (ADR 0050) found why the team stopped: its
    /// assessment reaches the lead like a nudge, but as an agent's claim, not
    /// as verified context.
    Advise {
        text: String,
        now_ms: i64,
    },
    /// The user's message to the lead: it reaches the lead's next supervision
    /// turn. A team that stopped for the user continues with it (like Resume,
    /// with the lead deciding from the message).
    Instruct {
        text: String,
        now_ms: i64,
    },
    /// The user or Switchyard asks for an intervention (ADR 0055); whether it
    /// waits for the user's approval is `intervene::authority`'s.
    Intervene {
        request: intervene::Request,
        now_ms: i64,
    },
    /// The user approves or declines a proposed intervention.
    DecideIntervention {
        id: u32,
        approve: bool,
        now_ms: i64,
    },
    /// Core could not carry out an approved intervention.
    InterventionFailed {
        id: u32,
        error: String,
    },
}

/// The reason a paused team shows (ADR 0058).
pub const PAUSED_REASON: &str = "paused by the user: running turns were interrupted and nothing new starts";

/// What Core must do after committing the decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    /// Start (or resume) the supervisor's session with this checkpoint.
    Supervise {
        checkpoint: Checkpoint,
    },
    /// Start a work turn: an M6 assignment of the task to its owner, with the
    /// supervisor's instructions in its context.
    Work {
        task: String,
        agent: String,
        instructions: Vec<String>,
    },
    /// Interrupt the running work turn at once (an observation, or an
    /// intervention: Core reports a failure to carry it out).
    Interrupt {
        task: String,
        intervention: Option<u32>,
    },
    /// Stop whatever runs (the organization was cancelled).
    Stop,
    /// The objective is finished: hand it to delivery (M7, the user's approval).
    Deliver {
        summary: String,
    },
}

/// A journal-worthy change.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Created,
    AgentAdded {
        key: String,
    },
    TaskDelegated {
        key: String,
    },
    /// New work outside the agreed scope waits for the user (ADR 0046).
    ScopeProposed {
        key: String,
    },
    /// The independent goal check judged the team (ADR 0046).
    GoalChecked {
        verdict: goal::Verdict,
        summary: String,
    },
    Assessed {
        task: String,
        verdict: Verdict,
        by: String,
        text: Option<String>,
    },
    Observed {
        task: String,
        text: String,
    },
    Escalated {
        by: String,
        to: EscalateTo,
        question: String,
    },
    DirectiveRejected {
        by: String,
        error: String,
    },
    Waiting {
        reason: String,
    },
    Paused,
    Resumed,
    /// An intervention was requested or changed status (ADR 0055).
    Intervention {
        id: u32,
    },
    /// The user changed the team's budget (ADR 0057).
    BudgetChanged {
        before: Budget,
        after: Budget,
        revision: u32,
    },
    /// The team reached the warning share of its budget (ADR 0057).
    BudgetWarning {
        text: String,
    },
    Done {
        summary: String,
    },
    Cancelled {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub state: OrgState,
    pub action: Action,
    pub changes: Vec<Change>,
    pub context: Vec<NewContext>,
    /// Organization tasks created by this decision (Core creates their M6 tasks).
    pub created_tasks: Vec<String>,
    /// Tasks whose M6 task Core must complete (`true`) or cancel (`false`).
    pub closed_tasks: Vec<(String, bool)>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OrgError {
    #[error("the organization is {0}")]
    NotAllowed(&'static str),
    /// An intervention that cannot be made, with the reason (ADR 0055).
    #[error("{0}")]
    Refused(String),
}

/// `path` lies in `scope` (an entry is a directory or file; `.` is everything).
pub fn in_scope(path: &str, scope: &[String]) -> bool {
    let path = path.trim_start_matches("./");
    scope.iter().any(|s| {
        let s = s.trim().trim_start_matches("./").trim_end_matches('/');
        s.is_empty() || s == "." || path == s || path.starts_with(&format!("{s}/"))
    })
}

fn norm_title(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

impl OrgState {
    /// A spent limit that only the user can lift, and the lead cannot act on
    /// (it has no turn to). Cost and tokens: only raising them in the settings
    /// helps. Supervision turns: Resume grants a fresh batch. The time limit is
    /// not one: Resume extends it.
    pub fn spent_limit(&self) -> Option<String> {
        self.spent_budget().or_else(|| self.spent_turns())
    }

    /// The team's current budget (ADR 0057).
    pub fn budget(&self) -> Budget {
        Budget { max_cost_usd: self.limits.max_cost_usd, max_tokens: self.limits.max_tokens }
    }

    /// The share of each budget used, on what was measured (a lower bound when
    /// some turns reported nothing). Cost: Claude's API-price estimates only.
    pub fn budget_use(&self) -> BudgetUse {
        let l = &self.limits;
        BudgetUse {
            tokens_percent: l.max_tokens.filter(|m| *m > 0).map(|m| self.tokens.saturating_mul(100) / m),
            cost_percent: match (l.max_cost_usd, self.usage.estimated_cost_usd) {
                (Some(m), Some(c)) if m > 0.0 => Some((c * 100.0 / m).floor() as u64),
                _ => None,
            },
        }
    }

    /// The measured usage of the team's sessions (ADR 0053). Called by Core
    /// before every decision, so a decision that could start work sees every
    /// turn that ended before it, failed and interrupted ones included.
    pub fn set_usage(&mut self, totals: crate::usage::Totals) {
        self.tokens = totals.total_tokens;
        self.cost_usd = totals.estimated_cost_usd.unwrap_or(0.0);
        self.usage = totals;
    }

    /// Limits are enforced on what was measured: turns without token counts or
    /// cost estimates are not counted as anything, so the figure is a lower
    /// bound, and the reason says so.
    pub fn spent_budget(&self) -> Option<String> {
        let l = &self.limits;
        if l.max_cost_usd.is_some_and(|m| self.cost_usd >= m) {
            let gap = match self.usage.turns_without_cost {
                0 => String::new(),
                n => format!(
                    ", at least: {n} {} no estimate",
                    if n == 1 { "turn reported" } else { "turns reported" }
                ),
            };
            return Some(format!(
                "the organization reached its cost limit (${:.2} estimated at API prices{gap}). Raise this team's budget \
                 to continue.",
                self.cost_usd
            ));
        }
        if l.max_tokens.is_some_and(|m| self.tokens >= m) {
            let gap = match self.usage.turns_without_tokens {
                0 => String::new(),
                n => format!(
                    ", at least: {n} {} no token counts",
                    if n == 1 { "turn reported" } else { "turns reported" }
                ),
            };
            return Some(format!(
                "the organization reached its token limit ({} tokens measured{gap}). Raise this team's budget to \
                 continue.",
                self.tokens
            ));
        }
        None
    }

    /// Supervision turns the team may use: the limit plus what the user granted.
    pub fn supervision_turn_budget(&self) -> u32 {
        self.limits.max_supervision_turns.saturating_add(self.supervision_turns_granted)
    }

    fn spent_turns(&self) -> Option<String> {
        (self.supervision_turns >= self.supervision_turn_budget()).then(|| {
            format!(
                "the team used its {} supervision turns. Resume to give it {} more, or stop the team.",
                self.supervision_turn_budget(),
                self.limits.max_supervision_turns
            )
        })
    }

    pub fn agent(&self, key: &str) -> Option<&Agent> {
        self.agents.iter().find(|a| a.key == key)
    }
    fn agent_mut(&mut self, key: &str) -> Option<&mut Agent> {
        self.agents.iter_mut().find(|a| a.key == key)
    }
    pub fn task(&self, key: &str) -> Option<&OrgTask> {
        self.tasks.iter().find(|t| t.key == key)
    }
    fn task_mut(&mut self, key: &str) -> Option<&mut OrgTask> {
        self.tasks.iter_mut().find(|t| t.key == key)
    }
    pub fn task_by_id(&self, id: Uuid) -> Option<&OrgTask> {
        self.tasks.iter().find(|t| t.task_id == Some(id))
    }
    pub fn agent_by_id(&self, id: Uuid) -> Option<&Agent> {
        self.agents.iter().find(|a| a.id == id)
    }

    /// `key` is `boss` or reports to `boss`, directly or indirectly.
    pub fn in_subtree(&self, key: &str, boss: &str) -> bool {
        let mut cur = Some(key.to_owned());
        let mut hops = 0;
        while let Some(k) = cur {
            if k == boss {
                return true;
            }
            hops += 1;
            if hops > self.agents.len() + 1 {
                return false;
            }
            cur = self.agent(&k).and_then(|a| a.reports_to.clone());
        }
        false
    }

    /// The supervisor that reviews `task`: the owner of its coordination task.
    pub fn reviewer_of(&self, task: &str) -> Option<String> {
        let t = self.task(task)?;
        match &t.parent {
            Some(p) => self.task(p).map(|p| p.owner.clone()),
            None => None,
        }
    }

    pub fn children(&self, parent: &str) -> impl Iterator<Item = &OrgTask> {
        self.tasks.iter().filter(move |t| t.parent.as_deref() == Some(parent))
    }

    fn enqueue(&mut self, supervisor: &str, task: &str, item: CheckpointItem) {
        if let Some(c) = self.queue.iter_mut().find(|c| c.supervisor == supervisor && c.task == task) {
            c.items.push(item);
        } else {
            self.queue.push(Checkpoint {
                supervisor: supervisor.into(),
                task: task.into(),
                items: vec![item],
            });
        }
    }

    /// The coordination task a supervisor's checkpoints default to.
    fn home_task(&self, supervisor: &str) -> Option<String> {
        self.tasks
            .iter()
            .find(|t| t.owner == supervisor && t.work == WorkKind::Coordination && !t.state.is_final())
            .or_else(|| self.tasks.iter().find(|t| t.owner == supervisor && t.work == WorkKind::Coordination))
            .map(|t| t.key.clone())
    }
}

fn ctx(
    kind: ContextKind,
    status: ContextStatus,
    text: String,
    task: Option<&str>,
    source: &str,
) -> NewContext {
    NewContext {
        kind,
        status,
        text,
        task: task.map(str::to_owned),
        agent: None,
        source: source.into(),
        supersedes: None,
    }
}

/// Decides what happens next. Inputs that do not match what is running
/// (replays, stale events) change nothing.
pub fn decide(state: &OrgState, input: &Input) -> Result<Decision, OrgError> {
    let mut d = decide_inner(state, input)?;
    let ended = match input {
        Input::Worked { outcome, .. } => Some(outcome.summary().trim().to_owned()),
        Input::Interrupted { reason } | Input::Cancel { reason } => Some(reason.clone()),
        _ => None,
    };
    intervene::settle(&mut d, ended.as_deref());
    budget_watch(&mut d);
    Ok(d)
}

fn decide_inner(state: &OrgState, input: &Input) -> Result<Decision, OrgError> {
    let mut d = Decision {
        state: state.clone(),
        action: Action::None,
        changes: Vec::new(),
        context: Vec::new(),
        created_tasks: Vec::new(),
        closed_tasks: Vec::new(),
    };
    let finished = matches!(state.status, OrgStatus::Done | OrgStatus::Cancelled);
    match input {
        Input::Start { objective, lead, now_ms } => {
            if !state.agents.is_empty() {
                return Err(OrgError::NotAllowed("already started"));
            }
            d.state.started_at_ms = *now_ms;
            d.state.status = OrgStatus::Running;
            d.state.agents.push(lead.as_ref().clone());
            let mut root = objective.as_ref().clone();
            root.state = TaskState::Planning;
            d.context.push(ctx(
                ContextKind::Objective,
                ContextStatus::Verified,
                format!(
                    "{}{}",
                    root.title,
                    root.description.as_deref().map(|s| format!(": {s}")).unwrap_or_default()
                ),
                Some(&root.key),
                "user",
            ));
            for c in &root.acceptance {
                d.context.push(ctx(
                    ContextKind::Criterion,
                    ContextStatus::Verified,
                    c.clone(),
                    Some(&root.key),
                    "user",
                ));
            }
            d.state.tasks.push(root);
            d.changes.push(Change::Created);
            d.changes.push(Change::AgentAdded { key: lead.key.clone() });
            schedule(&mut d, *now_ms);
        }
        Input::Reopen { text, now_ms } => {
            if state.status != OrgStatus::Done {
                return Err(OrgError::NotAllowed("not finished"));
            }
            d.state.status = OrgStatus::Running;
            d.state.reason = None;
            d.state.final_summary = None;
            let has_children = d.state.children(ROOT).next().is_some();
            if let Some(root) = d.state.task_mut(ROOT) {
                root.state = if has_children { TaskState::Delegated } else { TaskState::Planning };
            }
            if let Some(a) = d.state.agent_mut(LEAD) {
                a.status = AgentStatus::Idle;
            }
            d.state.enqueue(
                LEAD,
                ROOT,
                CheckpointItem::Instruction { from: "the user".into(), text: text.clone() },
            );
            d.context.push(ctx(
                ContextKind::Instruction,
                ContextStatus::Verified,
                format!("The user sent the result back from delivery: {text}"),
                Some(ROOT),
                "user",
            ));
            d.changes.push(Change::Resumed);
            schedule(&mut d, *now_ms);
        }
        Input::Instruct { .. } if finished => return Err(OrgError::NotAllowed("the team has finished")),
        Input::SetBudget { .. } if finished => return Err(OrgError::NotAllowed("the team has finished")),
        _ if finished => return Ok(d),
        Input::Supervised { agent, directive, block, selections, new_ids, now_ms } => {
            let Activity::Supervising { checkpoint } = &state.activity else { return Ok(d) };
            if checkpoint.supervisor != *agent {
                return Ok(d);
            }
            let checkpoint = checkpoint.clone();
            d.state.activity = Activity::Idle;
            d.state.supervising_session = None;
            if let Some(a) = d.state.agent_mut(agent) {
                a.status = AgentStatus::Idle;
            }
            // The supervisor's provider ran a turn: it is not out.
            if let Some(p) = provider_of(state, agent) {
                d.state.unavailable.remove(&p);
            }
            let applied = match directive {
                Ok(dir) => apply_directive(&mut d, &checkpoint, dir, selections, new_ids, *now_ms),
                Err(e) => Err(e.clone()),
            };
            d.state.supervision_failures = 0;
            match applied {
                Ok(()) => d.state.repairs = 0,
                Err(error) => {
                    d.changes.push(Change::DirectiveRejected { by: agent.clone(), error: error.clone() });
                    d.state.repairs += 1;
                    let mut retry = checkpoint.clone();
                    retry.items.retain(|i| !matches!(i, CheckpointItem::Rejected { .. }));
                    retry
                        .items
                        .push(CheckpointItem::Rejected { error: error.clone(), directive: block.clone() });
                    d.state.queue.insert(0, retry);
                    if d.state.repairs > MAX_REPAIRS {
                        let n = d.state.repairs;
                        wait(
                            &mut d,
                            format!(
                                "{}'s directive was rejected {n} times in a row (last: {error}). Resume to let it try again.",
                                title_of(state, agent),
                            ),
                        );
                        d.state.repairs = 0;
                    }
                }
            }
            schedule(&mut d, *now_ms);
        }
        Input::SupervisionFailed { agent, reason, now_ms, setback } => {
            let Activity::Supervising { checkpoint } = &state.activity else { return Ok(d) };
            if checkpoint.supervisor != *agent {
                return Ok(d);
            }
            let checkpoint = unfinished(state, checkpoint, reason);
            d.state.activity = Activity::Idle;
            d.state.supervising_session = None;
            if let Some(a) = d.state.agent_mut(agent) {
                a.status = AgentStatus::Idle;
            }
            // The same checkpoint is asked again: nothing in it was handled.
            d.state.queue.insert(0, checkpoint);
            if let Some(sb) = setback {
                // The provider, not the directive (ADR 0049): the turn did not
                // run, so it uses none of the team's supervision budget.
                d.state.supervision_turns = d.state.supervision_turns.saturating_sub(1);
                d.state.turns_since_progress = d.state.turns_since_progress.saturating_sub(1);
                let text =
                    format!("{}'s turn could not run: {}", title_of(state, agent), sb.describe(*now_ms));
                d.changes.push(Change::Observed { task: ROOT.into(), text: text.clone() });
                d.context.push(ctx(
                    ContextKind::Observation,
                    ContextStatus::Verified,
                    text.clone(),
                    None,
                    "core",
                ));
                if let Some(p) = provider_of(state, agent) {
                    d.state.unavailable.insert(
                        p,
                        Outage { reason: sb.describe(*now_ms), since_ms: *now_ms, until_ms: sb.retry_at_ms },
                    );
                }
                if sb.retry_at_ms.is_none() {
                    let remedy = sb.remedy.clone().unwrap_or_else(|| "Fix it".into());
                    wait(&mut d, format!("{text}. {remedy}, then resume; or stop the team."));
                }
                schedule(&mut d, *now_ms);
                return Ok(d);
            }
            d.state.supervision_failures += 1;
            let text = format!("{}'s turn failed: {reason}", title_of(state, agent));
            d.changes.push(Change::Observed { task: ROOT.into(), text: text.clone() });
            d.context.push(ctx(
                ContextKind::Observation,
                ContextStatus::Verified,
                text.clone(),
                None,
                "core",
            ));
            if d.state.supervision_failures > d.state.limits.max_retries {
                d.state.supervision_failures = 0;
                if let Some(p) = provider_of(state, agent) {
                    d.state
                        .unavailable
                        .insert(p, Outage { reason: reason.clone(), since_ms: *now_ms, until_ms: None });
                }
                wait(
                    &mut d,
                    format!(
                        "{text}. Its provider may be unavailable (a usage limit, an outage). Resume to try again, or \
                         change the lead's provider and start the team again."
                    ),
                );
            }
            schedule(&mut d, *now_ms);
        }
        Input::Worked { task, outcome, evidence, report_incomplete, now_ms } => {
            let Activity::Working { task: running, agent, .. } = &state.activity else { return Ok(d) };
            if running != task {
                return Ok(d);
            }
            let agent = agent.clone();
            d.state.activity = Activity::Idle;
            if let Some(a) = d.state.agent_mut(&agent) {
                a.status = AgentStatus::Idle;
            }
            on_worked(&mut d, task, outcome, evidence, *report_incomplete, *now_ms);
            schedule(&mut d, *now_ms);
        }
        Input::Observed { task, observation } => {
            let Activity::Working { task: running, agent, interrupting } = &state.activity else {
                return Ok(d);
            };
            if running != task || *interrupting {
                return Ok(d);
            }
            let text = format!("{} {}", title_of(state, agent), observation.describe());
            d.state.activity =
                Activity::Working { task: task.clone(), agent: agent.clone(), interrupting: true };
            d.changes.push(Change::Observed { task: task.clone(), text: text.clone() });
            d.context.push(ctx(
                ContextKind::Observation,
                ContextStatus::Verified,
                text.clone(),
                Some(task),
                "core",
            ));
            if let Some(r) = d.state.reviewer_of(task) {
                let home = d.state.task(task).and_then(|t| t.parent.clone()).unwrap_or_default();
                d.state.enqueue(&r, &home, CheckpointItem::Observed { task: task.clone(), text });
            }
            d.action = Action::Interrupt { task: task.clone(), intervention: None };
        }
        Input::TaskClosed { task, status, now_ms } => {
            let Some(t) = state.task(task).cloned() else { return Ok(d) };
            if t.state.is_final()
                || t.parent.is_none()
                || matches!(state.status, OrgStatus::Done | OrgStatus::Cancelled)
            {
                return Ok(d);
            }
            let mut stack = vec![task.clone()];
            let mut stopped = false;
            while let Some(k) = stack.pop() {
                let kids: Vec<String> = d.state.children(&k).map(|c| c.key.clone()).collect();
                if let Some(tt) = d.state.task_mut(&k)
                    && !tt.state.is_final()
                {
                    tt.state = TaskState::Cancelled;
                    // Its own M6 task is already closed; the open ones under it are closed now.
                    if &k != task {
                        d.closed_tasks.push((k.clone(), false));
                    }
                }
                if matches!(&state.activity, Activity::Working { task: running, .. } if *running == k) {
                    stopped = true;
                }
                stack.extend(kids);
            }
            if stopped && let Activity::Working { agent, .. } = &state.activity {
                let agent = agent.clone();
                d.state.activity = Activity::Idle;
                if let Some(a) = d.state.agent_mut(&agent) {
                    a.status = AgentStatus::Idle;
                }
            }
            let text = format!(
                "The user {status} \u{201c}{}\u{201d} outside the organization; decide what happens to the work that depended on it.",
                t.title
            );
            d.changes.push(Change::Observed { task: task.clone(), text: text.clone() });
            d.context.push(ctx(
                ContextKind::Observation,
                ContextStatus::Verified,
                text.clone(),
                Some(task),
                "user",
            ));
            if let Some(r) = d.state.reviewer_of(task) {
                let home = t.parent.clone().unwrap_or_default();
                d.state.enqueue(&r, &home, CheckpointItem::Observed { task: task.clone(), text });
            }
            // A wait that was not a question to the user (a step that could not
            // start, for example on this very task) is over: the supervisor decides.
            if state.status == OrgStatus::Waiting && state.question_from.is_none() {
                d.state.status = OrgStatus::Running;
                d.state.reason = None;
                d.changes.push(Change::Resumed);
            }
            if d.state.status == OrgStatus::Running {
                schedule(&mut d, *now_ms);
            }
        }
        Input::GoalChecked { report, now_ms } => {
            if matches!(state.status, OrgStatus::Done | OrgStatus::Cancelled) {
                return Ok(d);
            }
            let mut report = report.clone();
            report.at_ms = *now_ms;
            d.state.goal = Some(report.clone());
            d.state.goal_due = false;
            d.state.last_goal_check_ms = *now_ms;
            d.changes.push(Change::GoalChecked { verdict: report.verdict, summary: report.summary.clone() });
            d.context.push(ctx(
                ContextKind::Progress,
                ContextStatus::Claim,
                format!("Goal check ({}): {}", report.verdict.as_str().replace('_', " "), report.summary),
                None,
                "goal-check",
            ));
            match report.verdict {
                goal::Verdict::OnTrack => {}
                goal::Verdict::Done => {
                    if let Some(lead) =
                        d.state.agents.iter().find(|a| a.reports_to.is_none()).map(|a| a.key.clone())
                    {
                        let text = format!(
                            "The independent goal check finds every criterion of the objective met: {} If you agree, \
                             finish now: say \"done\": true. If not, say exactly which criterion is still open and why.",
                            report.summary
                        );
                        // A waiting team keeps its reason: the lead reads this
                        // when the user resumes it.
                        d.state.enqueue(&lead, ROOT, CheckpointItem::Observed { task: ROOT.into(), text });
                        if d.state.status == OrgStatus::Running {
                            schedule(&mut d, *now_ms);
                        }
                    }
                }
                goal::Verdict::Drifting | goal::Verdict::Looping => {
                    // Only a running team is stopped; a waiting one keeps the
                    // reason it waits for (the report is shown either way).
                    if d.state.status == OrgStatus::Running {
                        let off: Vec<String> = report
                            .off_goal
                            .iter()
                            .map(|k| {
                                d.state.task(k).map_or(k.clone(), |t| format!("\u{201c}{}\u{201d}", t.title))
                            })
                            .collect();
                        let what = if report.verdict == goal::Verdict::Drifting {
                            "drifting from"
                        } else {
                            "going in circles on"
                        };
                        wait(
                            &mut d,
                            format!(
                                "The independent goal check finds the team {what} the objective: {}{} Resume to continue \
                                 anyway, tell the lead how to refocus (Ask the supervisor), or stop the team.",
                                report.summary,
                                if off.is_empty() {
                                    String::new()
                                } else {
                                    format!(" Off the objective: {}.", off.join(", "))
                                }
                            ),
                        );
                    }
                }
            }
        }
        Input::ScopeDecision { key, approve, now_ms } => {
            let Some(t) = state.task(key).cloned() else {
                return Err(OrgError::NotAllowed("no such task"));
            };
            if t.state != TaskState::Proposed {
                return Err(OrgError::NotAllowed("the task is not waiting for your approval"));
            }
            let text = if *approve {
                if let Some(tt) = d.state.task_mut(key) {
                    tt.state = TaskState::Waiting;
                }
                format!(
                    "The user approved the new work \u{201c}{}\u{201d}; it is part of the plan now.",
                    t.title
                )
            } else {
                if let Some(tt) = d.state.task_mut(key) {
                    tt.state = TaskState::Cancelled;
                }
                d.closed_tasks.push((key.clone(), false));
                format!(
                    "The user declined the new work \u{201c}{}\u{201d}: stay within the agreed plan and finish the objective.",
                    t.title
                )
            };
            d.context.push(ctx(
                ContextKind::Decision,
                ContextStatus::Decided,
                text.clone(),
                Some(key),
                "user",
            ));
            if let Some(r) = d.state.reviewer_of(key) {
                let home = t.parent.clone().unwrap_or_else(|| ROOT.into());
                d.state.enqueue(&r, &home, CheckpointItem::Observed { task: key.clone(), text });
            }
            if d.state.status == OrgStatus::Waiting && d.state.question_from.is_none() {
                d.state.status = OrgStatus::Running;
                d.state.reason = None;
                d.changes.push(Change::Resumed);
            }
            if d.state.status == OrgStatus::Running {
                schedule(&mut d, *now_ms);
            }
        }
        Input::Nudge { text, now_ms } | Input::Advise { text, now_ms } => {
            if matches!(state.status, OrgStatus::Done | OrgStatus::Cancelled) || state.question_from.is_some()
            {
                return Ok(d);
            }
            let Some(lead) = state.agents.iter().find(|a| a.reports_to.is_none()).map(|a| a.key.clone())
            else {
                return Ok(d);
            };
            let (status, author) = match input {
                Input::Advise { .. } => (ContextStatus::Claim, "diagnostician"),
                _ => (ContextStatus::Verified, "core"),
            };
            d.changes.push(Change::Observed { task: ROOT.into(), text: text.clone() });
            d.context.push(ctx(ContextKind::Observation, status, text.clone(), None, author));
            d.state.enqueue(&lead, ROOT, CheckpointItem::Observed { task: ROOT.into(), text: text.clone() });
            if d.state.status == OrgStatus::Waiting {
                d.state.status = OrgStatus::Running;
                d.state.reason = None;
                d.changes.push(Change::Resumed);
            }
            if d.state.status == OrgStatus::Running {
                schedule(&mut d, *now_ms);
            }
        }
        Input::Interrupted { reason } => match &state.activity {
            Activity::Idle => {}
            Activity::Supervising { checkpoint } => {
                // Ask the same supervisor again on resume; nothing restarts by itself.
                d.state.queue.insert(0, unfinished(state, checkpoint, reason));
                d.state.activity = Activity::Idle;
                d.state.supervising_session = None;
                if let Some(a) = d.state.agent_mut(&checkpoint.supervisor) {
                    a.status = AgentStatus::Idle;
                }
                if state.status == OrgStatus::Paused {
                    // ADR 0058: a pause stays a pause; Resume asks the supervisor again.
                    d.state.reason = Some(format!("{PAUSED_REASON} ({reason}); Resume to continue"));
                } else {
                    wait(&mut d, format!("{reason}. Resume to continue the supervision turn."));
                }
            }
            Activity::Working { task, agent, .. } if state.status == OrgStatus::Paused => {
                // ADR 0058: interrupted work is never run again by itself: its
                // supervisor gets an account of it on Resume and decides.
                let (task, agent) = (task.clone(), agent.clone());
                d.state.activity = Activity::Idle;
                if let Some(a) = d.state.agent_mut(&agent) {
                    a.status = AgentStatus::Idle;
                }
                let outcome = WorkerOutcome::Interrupted { reason: reason.clone() };
                on_worked(&mut d, &task, &outcome, &Evidence::default(), false, state.started_at_ms);
                d.state.reason = Some(format!("{PAUSED_REASON}; Resume to continue"));
            }
            Activity::Working { task, agent, .. } => {
                if let Some(t) = d.state.task_mut(task) {
                    t.state = TaskState::Ready;
                }
                if let Some(a) = d.state.agent_mut(agent) {
                    a.status = AgentStatus::Idle;
                }
                d.state.activity = Activity::Idle;
                wait(&mut d, format!("{reason}. Resume to run the interrupted work again."));
            }
        },
        Input::Tick { now_ms } => {
            // A wait for a provider is over (ADR 0049): continue as a resume would.
            if state.status == OrgStatus::Waiting
                && state.question_from.is_none()
                && state.resume_at_ms.is_some_and(|t| t <= *now_ms)
            {
                d.state.status = OrgStatus::Running;
                d.state.reason = None;
                d.state.resume_at_ms = None;
                d.state.auto_resumes += 1;
                d.state.started_at_ms = *now_ms;
                d.changes.push(Change::Resumed);
            }
            schedule(&mut d, *now_ms);
        }
        Input::Pause => {
            // ADR 0058: pause means stop. Core interrupts every running turn of
            // the team (the lead, members and side sessions); a running work
            // turn comes back as interrupted and goes to its supervisor.
            let waiting = state.status == OrgStatus::Waiting && state.question_from.is_none();
            if state.status == OrgStatus::Running || waiting {
                d.state.status = OrgStatus::Paused;
                d.state.reason = Some(PAUSED_REASON.into());
                d.state.resume_at_ms = None;
                d.changes.push(Change::Paused);
                if let Activity::Working { task, agent, interrupting: false } = &state.activity {
                    d.state.activity =
                        Activity::Working { task: task.clone(), agent: agent.clone(), interrupting: true };
                }
            }
        }
        Input::ResumeWaiting { now_ms } => {
            if state.status == OrgStatus::Waiting {
                return decide_inner(state, &Input::Resume { now_ms: *now_ms });
            }
        }
        Input::Resume { now_ms } => {
            if matches!(state.status, OrgStatus::Paused | OrgStatus::Waiting) {
                if state.question_from.is_some() {
                    return Err(OrgError::NotAllowed("waiting for your answer"));
                }
                d.state.status = OrgStatus::Running;
                d.state.reason = None;
                d.state.resume_at_ms = None;
                d.state.auto_resumes = 0;
                // A fresh budget of wall-clock time from now.
                d.state.started_at_ms = *now_ms;
                grant_one_more_turn(&mut d.state);
                d.changes.push(Change::Resumed);
                schedule(&mut d, *now_ms);
            }
        }
        Input::Instruct { text, now_ms } => {
            if !matches!(state.status, OrgStatus::Running | OrgStatus::Paused | OrgStatus::Waiting) {
                return Err(OrgError::NotAllowed("the team is not running"));
            }
            if state.question_from.is_some() {
                return Err(OrgError::NotAllowed("the lead asked you a question: answer it instead"));
            }
            d.state.enqueue(
                LEAD,
                ROOT,
                CheckpointItem::Instruction { from: "the user".into(), text: text.clone() },
            );
            d.context.push(ctx(
                ContextKind::Instruction,
                ContextStatus::Verified,
                format!("The user told the lead: {text}"),
                Some(ROOT),
                "user",
            ));
            if state.status == OrgStatus::Waiting {
                d.state.status = OrgStatus::Running;
                d.state.reason = None;
                d.state.started_at_ms = *now_ms;
                grant_one_more_turn(&mut d.state);
                d.changes.push(Change::Resumed);
            }
            schedule(&mut d, *now_ms);
        }
        Input::Intervene { request, now_ms } => {
            if finished {
                return Err(OrgError::NotAllowed("finished"));
            }
            intervene::request(&mut d, request, *now_ms).map_err(OrgError::Refused)?;
            schedule(&mut d, *now_ms);
        }
        Input::DecideIntervention { id, approve, now_ms } => {
            intervene::decide(&mut d, *id, *approve, *now_ms).map_err(OrgError::Refused)?;
            // A team that waited only for this decision continues (like a scope decision).
            if d.state.status == OrgStatus::Waiting
                && d.state.question_from.is_none()
                && d.state.reason.as_deref().is_some_and(|r| r.starts_with(INTERVENTIONS_WAIT))
            {
                d.state.status = OrgStatus::Running;
                d.state.reason = None;
                d.changes.push(Change::Resumed);
            }
            schedule(&mut d, *now_ms);
        }
        Input::InterventionFailed { id, error } => intervene::failed(&mut d, *id, error),
        Input::Answer { text, now_ms } => {
            let Some(from) = state.question_from.clone() else {
                return Err(OrgError::NotAllowed("not waiting for an answer"));
            };
            let home = d.state.home_task(&from).unwrap_or_else(|| ROOT.into());
            let question = d.state.open_question.take();
            d.state.enqueue(&from, &home, CheckpointItem::Answer { text: text.clone(), question });
            d.context.push(ctx(
                ContextKind::Decision,
                ContextStatus::Verified,
                format!("The user answered: {text}"),
                None,
                "user",
            ));
            d.state.question_from = None;
            d.state.status = OrgStatus::Running;
            d.state.reason = None;
            d.changes.push(Change::Resumed);
            schedule(&mut d, *now_ms);
        }
        Input::Cancel { reason } => {
            d.state.status = OrgStatus::Cancelled;
            d.state.reason = Some(reason.clone());
            d.changes.push(Change::Cancelled { reason: reason.clone() });
            if d.state.activity != Activity::Idle {
                d.action = Action::Stop;
            }
            d.state.activity = Activity::Idle;
            d.state.queue.clear();
        }
        Input::SetLimits(l) => {
            // A project-wide change never raises, lowers or removes a running
            // team's budget (ADR 0057).
            let (cost, tokens) = (d.state.limits.max_cost_usd, d.state.limits.max_tokens);
            d.state.limits = l.clone();
            d.state.limits.max_cost_usd = cost;
            d.state.limits.max_tokens = tokens;
        }
        Input::SetBudget { max_cost_usd, max_tokens, expected_revision, now_ms } => {
            if *expected_revision != state.budget_revision {
                return Err(OrgError::Refused(format!(
                    "the budget changed since you looked at it (revision {} now, not {expected_revision}); \
                     review the current budget and try again",
                    state.budget_revision
                )));
            }
            if max_cost_usd.is_none() && max_tokens.is_none() {
                return Err(OrgError::Refused("name a new cost or token budget".into()));
            }
            if max_cost_usd.is_some_and(|c| !(c > 0.0 && c.is_finite())) {
                return Err(OrgError::Refused("the cost budget must be a positive amount".into()));
            }
            if *max_tokens == Some(0) {
                return Err(OrgError::Refused("the token budget must be positive".into()));
            }
            let before = state.budget();
            let was_spent = state.spent_budget().is_some();
            if let Some(c) = max_cost_usd {
                d.state.limits.max_cost_usd = Some(*c);
            }
            if let Some(t) = max_tokens {
                d.state.limits.max_tokens = Some(*t);
            }
            d.state.budget_revision += 1;
            d.changes.push(Change::BudgetChanged {
                before,
                after: d.state.budget(),
                revision: d.state.budget_revision,
            });
            // The user's new budget is the authorization to continue a team that
            // stopped at the old one; any other spent limit still holds it.
            if was_spent && state.status == OrgStatus::Waiting && d.state.spent_budget().is_none() {
                d.state.status = OrgStatus::Running;
                d.state.reason = None;
                d.changes.push(Change::Resumed);
                schedule(&mut d, *now_ms);
            }
        }
    }
    Ok(d)
}

/// The team's budget: what limits its cost and tokens (ADR 0057).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Budget {
    pub max_cost_usd: Option<f64>,
    pub max_tokens: Option<u64>,
}

/// How much of each budget is used, in whole percent of what was measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BudgetUse {
    pub tokens_percent: Option<u64>,
    pub cost_percent: Option<u64>,
}

impl BudgetUse {
    pub fn highest(&self) -> Option<u64> {
        self.tokens_percent.max(self.cost_percent)
    }
}

/// Warns once per budget revision when a running team reaches
/// [`BUDGET_WARN_PERCENT`] of either budget; the lead sees it in its budget
/// summary, the user in the journal and the team's status.
fn budget_watch(d: &mut Decision) {
    if matches!(d.state.status, OrgStatus::Done | OrgStatus::Cancelled)
        || d.state.budget_warned == Some(d.state.budget_revision)
        || d.state.spent_budget().is_some()
    {
        return;
    }
    let used = d.state.budget_use();
    let Some(p) = used.highest().filter(|p| *p >= BUDGET_WARN_PERCENT) else { return };
    d.state.budget_warned = Some(d.state.budget_revision);
    let what = if used.tokens_percent == Some(p) { "token" } else { "cost" };
    d.changes.push(Change::BudgetWarning {
        text: format!(
            "The team has used {p}% of its {what} budget. At 100% it stops until you raise the budget."
        ),
    });
}

/// The user decided to continue: one more attempt at a task the loop guard
/// held, and a fresh count of turns without progress.
fn grant_one_more_turn(state: &mut OrgState) {
    // The user's go-ahead at a spent turn budget is a fresh batch of turns:
    // without it, Resume would stop at the same limit at once (the loop of
    // 2026-11-30).
    if state.spent_turns().is_some() {
        // Budget = limit + granted = turns used + limit.
        state.supervision_turns_granted = state.supervision_turns;
    }
    let max = state.limits.max_task_turns;
    for t in state.tasks.iter_mut().filter(|t| !t.state.is_final() && t.turns >= max) {
        t.turns = max.saturating_sub(1);
    }
    state.turns_since_progress = 0;
}

fn provider_of(state: &OrgState, agent: &str) -> Option<String> {
    state.agent(agent).map(|a| a.provider.clone())
}

fn title_of(state: &OrgState, key: &str) -> String {
    state.agent(key).map_or_else(|| key.to_owned(), |a| a.title.clone())
}

fn wait(d: &mut Decision, reason: String) {
    d.state.resume_at_ms = None;
    d.state.status = OrgStatus::Waiting;
    d.state.reason = Some(reason.clone());
    d.changes.push(Change::Waiting { reason });
}

/// Waits for a provider that is back at `until` (ADR 0049): the team
/// continues by itself then, at most `MAX_AUTO_RETRIES` times in a row.
fn wait_for_provider(d: &mut Decision, until: i64, why: String, now_ms: i64) {
    if d.state.auto_resumes >= MAX_AUTO_RETRIES {
        return wait(
            d,
            format!(
                "{why} The team already waited and continued {MAX_AUTO_RETRIES} times without a turn that ran. \
                 Resume to try again, message the lead, or stop the team."
            ),
        );
    }
    wait(
        d,
        format!(
            "{why} The team continues by itself {}. Resume to try now, message the lead, or stop the team.",
            crate::setback::within(until - now_ms)
        ),
    );
    d.state.resume_at_ms = Some(until);
}

/// Whether a failed tool operation counts toward the observation limit
/// (`Observation::RepeatedFailures`, ADR 0036). A command that ran and exited
/// non-zero carries its exit code and does not: a failing test or a probe that
/// finds nothing is evidence. A tool that could not do its work (an error
/// result, a command that did not run, a timeout) has none and counts.
/// Rejected operations never reach this check.
pub fn counts_as_tool_failure(exit_code: Option<i64>) -> bool {
    exit_code.is_none()
}

fn on_worked(
    d: &mut Decision,
    task: &str,
    outcome: &WorkerOutcome,
    evidence: &Evidence,
    report_incomplete: bool,
    now_ms: i64,
) {
    if let Some(tt) = d.state.task_mut(task) {
        tt.last_turn = Some(digest::TurnEnd::of(outcome, report_incomplete));
    }
    let limits = d.state.limits.clone();
    let Some(t) = d.state.task(task).cloned() else { return };
    let provider = provider_of(&d.state, &t.owner);
    let turn_failed = matches!(outcome, WorkerOutcome::TurnFailed { .. });
    if turn_failed {
        // Not a round of work: the loop guard counts only turns that ran.
        if let Some(tt) = d.state.task_mut(task) {
            tt.turns = tt.turns.saturating_sub(1);
        }
    } else if let Some(p) = &provider {
        // The provider ran a turn: it is not out.
        d.state.unavailable.remove(p);
    }
    if !turn_failed {
        d.state.auto_resumes = 0;
    }
    if let WorkerOutcome::TurnFailed { setback: Some(sb), .. } = outcome
        && let Some(p) = &provider
    {
        let said = sb.describe(now_ms);
        d.state
            .unavailable
            .insert(p.clone(), Outage { reason: said.clone(), since_ms: now_ms, until_ms: sb.retry_at_ms });
        if sb.retry_at_ms.is_some() {
            // A limit that clears by itself: the task waits for its provider
            // and runs again then (ADR 0049), instead of a retry into the limit.
            let text = format!(
                "{} could not run {}: {said}. It runs again when {p} is back.",
                title_of(&d.state, &t.owner),
                t.title
            );
            d.changes.push(Change::Observed { task: task.into(), text: text.clone() });
            d.context.push(ctx(ContextKind::Observation, ContextStatus::Verified, text, Some(task), "core"));
            if let Some(tt) = d.state.task_mut(task) {
                tt.state = TaskState::Ready;
            }
            return;
        }
    }
    let known_out = provider.as_deref().is_some_and(|p| d.state.outage(p, now_ms).is_some());
    let retry = match outcome {
        WorkerOutcome::Failed { .. } => t.attempts < limits.max_retries,
        // What only the user can fix fails the same way again.
        WorkerOutcome::TurnFailed { setback: Some(_), .. } => false,
        // A provider already known to be out is not tried again.
        WorkerOutcome::TurnFailed { .. } => t.attempts < limits.max_retries && !known_out,
        _ => false,
    };
    if turn_failed
        && !retry
        && let Some(p) = &provider
    {
        if !known_out {
            d.state.unavailable.insert(
                p.clone(),
                Outage { reason: outcome.summary().to_owned(), since_ms: now_ms, until_ms: None },
            );
        }
        let text = match outcome {
            WorkerOutcome::TurnFailed { setback: Some(sb), .. } => format!(
                "{p} could not run {}'s turn on {}: {}. {}; Switchyard starts no work on {p} for an hour, or until \
                 one of its turns succeeds.",
                title_of(&d.state, &t.owner),
                t.title,
                sb.describe(now_ms),
                sb.remedy.clone().unwrap_or_else(|| "Fix it".into())
            ),
            _ => format!(
                "{p} could not run {}'s turn on {}: {}. Switchyard starts no work on {p} for an hour, or until one \
                 of its turns succeeds.",
                title_of(&d.state, &t.owner),
                t.title,
                outcome.summary()
            ),
        };
        d.changes.push(Change::Observed { task: task.into(), text: text.clone() });
        d.context.push(ctx(ContextKind::Observation, ContextStatus::Verified, text, Some(task), "core"));
    }
    if retry {
        if let Some(t) = d.state.task_mut(task) {
            t.attempts += 1;
            t.state = TaskState::Ready;
            t.instructions.push(format!(
                "Your previous turn on this task ended without a usable result ({}). Continue the task and end \
                 with the report block.",
                outcome.summary()
            ));
        }
        return;
    }
    if let Some(t) = d.state.task_mut(task) {
        t.state = TaskState::Reported;
        t.summary = Some(outcome.summary().to_owned());
    }
    let owner = t.owner.clone();
    let src = format!("agent:{owner}");
    match outcome {
        WorkerOutcome::Delivered { summary } | WorkerOutcome::Reviewed { summary, .. } => {
            d.context.push(ctx(
                ContextKind::Deliverable,
                ContextStatus::Claim,
                summary.clone(),
                Some(task),
                &src,
            ));
        }
        WorkerOutcome::Challenge { summary, details } => {
            let text = match details {
                Some(x) => format!("{summary} Evidence: {x}"),
                None => summary.clone(),
            };
            d.context.push(ctx(ContextKind::Disagreement, ContextStatus::Proposal, text, Some(task), &src));
        }
        WorkerOutcome::Blocker { summary } => {
            d.context.push(ctx(ContextKind::Risk, ContextStatus::Claim, summary.clone(), Some(task), &src));
        }
        _ => {}
    }
    if !evidence.changed_files.is_empty() {
        d.context.push(ctx(
            ContextKind::Progress,
            ContextStatus::Verified,
            format!("Files changed in the workspace so far: {}", evidence.changed_files.join(", ")),
            Some(task),
            "core",
        ));
    }
    if !evidence.outside_scope.is_empty() {
        let text = format!(
            "{} changed files outside its scope ({}): {}",
            title_of(&d.state, &owner),
            t.scope.join(", "),
            evidence.outside_scope.join(", ")
        );
        d.changes.push(Change::Observed { task: task.into(), text: text.clone() });
        d.context.push(ctx(ContextKind::Observation, ContextStatus::Verified, text, Some(task), "core"));
    }
    if plan_only(&t, outcome, evidence) {
        if let Some(tt) = d.state.task_mut(task) {
            tt.sent_back = true;
            tt.state = TaskState::Ready;
            // Bounded by `sent_back`: not a turn of the loop guard.
            tt.turns = tt.turns.saturating_sub(1);
            tt.instructions.push(
                "Switchyard recorded no file change and no command in your previous turn on this task: it described \
                 the work instead of doing it. Do the work now: make the changes in your scope, run what checks them, \
                 then report. If the task truly needs no change, report that with the evidence (what you read and \
                 why nothing has to change)."
                    .to_owned(),
            );
        }
        let text = format!(
            "{}'s turn on {} changed no file and ran no command; Switchyard sent the task back to it once to do the \
             work, instead of asking its supervisor.",
            title_of(&d.state, &owner),
            t.title
        );
        d.context.push(ctx(ContextKind::Observation, ContextStatus::Verified, text, Some(task), "core"));
        return;
    }
    if auto_accepts(&t, outcome, evidence, report_incomplete) {
        // Its supervisor asked for no review of a clean report: accepted here,
        // as its own "accept" would. The objective passes the review gate if the
        // project requires one, and the user's delivery approval.
        let ran = evidence.checks.as_ref().map_or(0, |c| c.ran);
        if let Some(tt) = d.state.task_mut(task) {
            tt.state = TaskState::Accepted;
        }
        d.state.turns_since_progress = 0;
        d.state.goal_due = true;
        d.closed_tasks.push((task.to_owned(), true));
        let by = d
            .state
            .reviewer_of(task)
            .map(|r| title_of(&d.state, &r))
            .unwrap_or_else(|| "its supervisor".into());
        d.context.push(ctx(
            ContextKind::Deliverable,
            ContextStatus::Decided,
            format!(
                "Switchyard accepted {} without a supervision turn, as {by} asked for this task: its report is \
                 complete and claims every acceptance criterion met, nothing changed outside its scope, and \
                 Switchyard recorded {ran} commands with none failed or unfinished. {}",
                t.title,
                outcome.summary().trim()
            ),
            Some(task),
            "core",
        ));
        return;
    }
    if let (Some(r), Some(parent)) = (d.state.reviewer_of(task), t.parent.clone()) {
        d.state.enqueue(
            &r,
            &parent,
            CheckpointItem::Reported {
                task: task.into(),
                outcome: outcome.clone(),
                evidence: evidence.clone(),
            },
        );
    }
}

/// Applies a supervisor's directive atomically: on any error nothing changes
/// (the caller works on a copy of the state).
fn apply_directive(
    d: &mut Decision,
    checkpoint: &Checkpoint,
    dir: &Directive,
    selections: &BTreeMap<String, Result<Selected, String>>,
    new_ids: &BTreeMap<String, Uuid>,
    now_ms: i64,
) -> Result<(), String> {
    let me = checkpoint.supervisor.clone();
    let before = (d.state.clone(), d.context.len(), d.changes.len(), d.closed_tasks.len());
    let r = apply_directive_inner(d, checkpoint, &me, dir, selections, new_ids, now_ms);
    if r.is_err() {
        d.state = before.0;
        d.context.truncate(before.1);
        d.changes.truncate(before.2);
        d.closed_tasks.truncate(before.3);
        d.created_tasks.clear();
    }
    r
}

/// Keys a directive reuses, all at once and with what to do instead: a
/// supervisor that resends earlier, accepted parts of its plan would otherwise
/// learn of one repeat per rejected turn.
fn repeated_keys(state: &OrgState, dir: &Directive) -> Vec<String> {
    let mut out = Vec::new();
    let agents: Vec<&str> =
        dir.agents.iter().map(|a| a.key.as_str()).filter(|k| state.agent(k).is_some()).collect();
    if !agents.is_empty() {
        out.push(format!(
            "agent {} already exists: leave existing agents out of \"agents\" and name them as a task's owner",
            agents.join(", ")
        ));
    }
    for t in dir.tasks.iter().filter_map(|t| state.task(&t.key)) {
        out.push(format!(
            "a task with key {} already exists ({}): keys are never reused; to have that task redone, assess it \
             with verdict \"correct\"; for another round of work (a re-review after a fix, say), add a task with a \
             new key such as {}-2",
            t.key,
            t.state.as_str(),
            t.key
        ));
    }
    let new: BTreeSet<&str> = dir.tasks.iter().map(|t| t.key.as_str()).collect();
    for t in &dir.tasks {
        if let Some(c) = t.continues.as_deref()
            && state.task(c).is_none()
            && !new.contains(c)
        {
            out.push(format!(
                "task {}: \"continues\" names {c}, which is not a task key of the team (use a key such as {ROOT})",
                t.key
            ));
        }
    }
    out
}

fn apply_directive_inner(
    d: &mut Decision,
    checkpoint: &Checkpoint,
    me: &str,
    dir: &Directive,
    selections: &BTreeMap<String, Result<Selected, String>>,
    new_ids: &BTreeMap<String, Uuid>,
    now_ms: i64,
) -> Result<(), String> {
    let limits = d.state.limits.clone();
    let src = format!("agent:{me}");
    let repeated = repeated_keys(&d.state, dir);
    if !repeated.is_empty() {
        return Err(repeated.join("; "));
    }
    // Agents.
    for a in &dir.agents {
        if d.state.agent(&a.key).is_some() {
            return Err(format!("an agent with key {} already exists", a.key));
        }
        let boss = a.reports_to.clone().unwrap_or_else(|| me.to_owned());
        let Some(boss_agent) = d.state.agent(&boss).cloned() else {
            return Err(format!("{} would report to {boss}, who is not in the organization", a.key));
        };
        if !d.state.in_subtree(&boss, me) {
            return Err(format!("{} can only report to you or to someone in your scope", a.key));
        }
        if boss_agent.kind != AgentKind::Supervisor {
            return Err(format!("{} would report to {boss}, who is not a supervisor", a.key));
        }
        let depth = boss_agent.depth + 1;
        if depth > limits.max_depth {
            return Err(format!(
                "{} would be at level {depth}; the organization allows {} levels",
                a.key, limits.max_depth
            ));
        }
        if d.state.agents.len() as u32 >= limits.max_agents {
            return Err(format!(
                "the organization already has {} agents, its limit; finish with them or ask the user to raise the limit",
                d.state.agents.len()
            ));
        }
        let selected = match selections.get(&a.key) {
            Some(Ok(s)) => s.clone(),
            Some(Err(e)) => return Err(format!("no provider for {}: {e}", a.key)),
            None => return Err(format!("no provider was selected for {}", a.key)),
        };
        let id = *new_ids.get(&format!("agent:{}", a.key)).ok_or_else(|| format!("no id for {}", a.key))?;
        d.state.agents.push(Agent {
            id,
            key: a.key.clone(),
            title: a.title.trim().into(),
            kind: a.kind,
            reports_to: Some(boss),
            responsibility: a.responsibility.trim().into(),
            scope: a.scope.clone(),
            capabilities: a.capabilities.clone(),
            provider: selected.provider,
            model: selected.model,
            selection: selected.rationale,
            status: AgentStatus::Idle,
            created_by: me.into(),
            depth,
        });
        d.changes.push(Change::AgentAdded { key: a.key.clone() });
    }
    // Tasks.
    let mut planned: BTreeSet<String> = BTreeSet::new();
    let scope_agreed = d.state.scope_agreed;
    // The first breakdown of an agreed coordination task (the objective, or an
    // area delegated to a supervisor) is part of the agreed scope.
    let first_breakdown: BTreeSet<String> = d
        .state
        .tasks
        .iter()
        .filter(|t| t.state == TaskState::Planning && !t.late)
        .map(|t| t.key.clone())
        .collect();
    for t in &dir.tasks {
        if d.state.task(&t.key).is_some() {
            return Err(format!("a task with key {} already exists", t.key));
        }
        let parent = t.parent.clone().unwrap_or_else(|| checkpoint.task.clone());
        let Some(p) = d.state.task(&parent).cloned() else {
            return Err(format!("task {}: its parent {parent} does not exist", t.key));
        };
        if p.work != WorkKind::Coordination || p.owner != me || p.state.is_final() {
            return Err(format!(
                "task {}: you can only add work under an open coordination task you own",
                t.key
            ));
        }
        let Some(owner) = d.state.agent(&t.owner).cloned() else {
            return Err(format!("task {}: its owner {} is not in the organization", t.key, t.owner));
        };
        if !d.state.in_subtree(&owner.key, me) {
            return Err(format!("task {}: its owner must be someone in your scope", t.key));
        }
        let fits = match t.work {
            WorkKind::Coordination => owner.kind == AgentKind::Supervisor && owner.key != me,
            _ => owner.kind == AgentKind::Specialist,
        };
        if !fits {
            return Err(format!(
                "task {}: {} work must be owned by {}",
                t.key,
                t.work.as_str(),
                if t.work == WorkKind::Coordination {
                    "a supervisor that reports to you"
                } else {
                    "a specialist"
                }
            ));
        }
        if t.work.changes_files() && t.scope.is_empty() && owner.scope.is_empty() {
            return Err(format!("task {}: work that changes files needs a scope", t.key));
        }
        // A task this directive cancels can be replaced by one of the same
        // title in the same directive (assessments apply after new tasks).
        let title = norm_title(&t.title);
        let replaced = |k: &str| dir.assessments.iter().any(|a| a.task == k && a.verdict == Verdict::Cancel);
        if d.state
            .children(&parent)
            .any(|s| s.state != TaskState::Cancelled && !replaced(&s.key) && norm_title(&s.title) == title)
        {
            return Err(format!("a task titled {:?} already exists under {parent}", t.title));
        }
        for dep in &t.depends_on {
            if d.state.task(dep).is_none() && !planned.contains(dep) {
                return Err(format!("task {} depends on {dep}, which does not exist (yet)", t.key));
            }
        }
        if d.state.tasks.len() as u32 >= limits.max_tasks {
            return Err(format!(
                "the organization already has {} tasks, its limit; ask the user to raise it",
                d.state.tasks.len()
            ));
        }
        // Everything waits for its dependencies; coordination is planned once they are accepted.
        // After the first plan, new implementation work must continue an agreed
        // task; anything else is new scope and waits for the user (ADR 0046).
        // Investigation, documentation, testing and review support the objective
        // without widening what the product does; a late coordination area may be
        // added, but its own breakdown is not agreed.
        let continues_agreed = t.continues.as_deref().is_some_and(|k| {
            d.state.task(k).is_some_and(|x| !matches!(x.state, TaskState::Proposed | TaskState::Cancelled))
        });
        let breakdown = first_breakdown.contains(&parent);
        let unagreed = scope_agreed && !continues_agreed && !breakdown;
        let new_scope = unagreed && t.work == WorkKind::Implementation;
        let late = unagreed && t.work == WorkKind::Coordination;
        let state = if new_scope { TaskState::Proposed } else { TaskState::Waiting };
        let scope = if t.scope.is_empty() { owner.scope.clone() } else { t.scope.clone() };
        let task_id =
            *new_ids.get(&format!("task:{}", t.key)).ok_or_else(|| format!("no id for task {}", t.key))?;
        d.state.tasks.push(OrgTask {
            key: t.key.clone(),
            task_id: Some(task_id),
            title: t.title.trim().into(),
            description: t.description.clone(),
            work: t.work,
            parent: Some(parent.clone()),
            owner: owner.key.clone(),
            scope,
            acceptance: t.acceptance.clone(),
            depends_on: t.depends_on.clone(),
            state,
            corrections: 0,
            attempts: 0,
            turns: 0,
            retries: 0,
            late,
            instructions: Vec::new(),
            current_instructions: Vec::new(),
            refs: t.refs.clone(),
            auto_accept: t.auto_accept,
            sent_back: false,
            summary: None,
            created_by: me.into(),
            last_turn: None,
        });
        if let Some(p) = d.state.task_mut(&parent)
            && p.state == TaskState::Planning
        {
            p.state = TaskState::Delegated;
        }
        planned.insert(t.key.clone());
        d.created_tasks.push(t.key.clone());
        d.changes.push(Change::TaskDelegated { key: t.key.clone() });
        if new_scope {
            d.changes.push(Change::ScopeProposed { key: t.key.clone() });
            d.context.push(ctx(
                ContextKind::Decision,
                ContextStatus::Proposal,
                format!(
                    "{} proposes new work outside the agreed plan: \u{201c}{}\u{201d}. It starts only if the user approves it.",
                    title_of(&d.state, me),
                    t.title.trim()
                ),
                Some(&t.key),
                &format!("agent:{me}"),
            ));
        }
    }
    if !d.created_tasks.is_empty() {
        d.state.scope_agreed = true;
    }
    // Assessments.
    for a in &dir.assessments {
        let Some(t) = d.state.task(&a.task).cloned() else {
            return Err(format!("assessment of {}: no such task", a.task));
        };
        if d.state.reviewer_of(&a.task).as_deref() != Some(me) {
            return Err(format!("assessment of {}: it is not in your scope", a.task));
        }
        if t.state.is_final() {
            return Err(format!("assessment of {}: it is already {}", a.task, t.state.as_str()));
        }
        let evidence = a.evidence.as_deref().map(|e| format!(" Evidence: {e}")).unwrap_or_default();
        match a.verdict {
            Verdict::Accept => {
                if t.state != TaskState::Reported {
                    return Err(format!("assessment of {}: only reported work can be accepted", a.task));
                }
                let tt = d.state.task_mut(&a.task).ok_or("missing task")?;
                tt.state = TaskState::Accepted;
                d.state.turns_since_progress = 0;
                d.state.goal_due = true;
                d.closed_tasks.push((a.task.clone(), true));
                if t.work == WorkKind::Coordination
                    && let Some(o) = d.state.agent_mut(&t.owner)
                {
                    o.status = AgentStatus::Done;
                }
                d.context.push(ctx(
                    ContextKind::Deliverable,
                    ContextStatus::Decided,
                    format!(
                        "{} accepted {}: {}.{evidence}",
                        title_of(&d.state, me),
                        t.title,
                        t.summary.as_deref().unwrap_or_default().trim().trim_end_matches('.')
                    ),
                    Some(&a.task),
                    &src,
                ));
            }
            Verdict::Correct => {
                if t.state != TaskState::Reported {
                    return Err(format!("assessment of {}: only reported work can be corrected", a.task));
                }
                let text = a.instructions.clone().unwrap_or_default();
                if t.corrections >= d.state.limits.max_corrections {
                    return Err(format!(
                        "{} has had {} correction rounds, the limit: accept, reassign or cancel it, or escalate to the user",
                        a.task, t.corrections
                    ));
                }
                let tt = d.state.task_mut(&a.task).ok_or("missing task")?;
                tt.corrections += 1;
                tt.attempts = 0;
                if !a.refs.is_empty() {
                    tt.refs = a.refs.clone();
                }
                if t.work == WorkKind::Coordination {
                    // The sub-supervisor gets the instruction in its next supervision turn.
                    tt.state = TaskState::Delegated;
                    d.state.enqueue(
                        &t.owner,
                        &a.task,
                        CheckpointItem::Instruction { from: me.into(), text: text.clone() },
                    );
                } else {
                    tt.state = TaskState::Ready;
                    tt.instructions.push(text.clone());
                }
                d.context.push(ctx(
                    ContextKind::Instruction,
                    ContextStatus::Decided,
                    format!("{text}{evidence}"),
                    Some(&a.task),
                    &src,
                ));
            }
            Verdict::Reassign => {
                let to = a.to.clone().unwrap_or_default();
                let Some(new_owner) = d.state.agent(&to).cloned() else {
                    return Err(format!("reassignment of {}: {to} is not in the organization", a.task));
                };
                if !d.state.in_subtree(&to, me)
                    || new_owner.kind != AgentKind::Specialist
                    || t.work == WorkKind::Coordination
                {
                    return Err(format!(
                        "reassignment of {}: {to} must be a specialist in your scope",
                        a.task
                    ));
                }
                if matches!(t.state, TaskState::Working) {
                    return Err(format!("reassignment of {}: it is being worked on", a.task));
                }
                let tt = d.state.task_mut(&a.task).ok_or("missing task")?;
                tt.owner = to.clone();
                tt.attempts = 0;
                // Another agent's attempt: the loop guard counts its turns afresh.
                tt.turns = 0;
                tt.state = if t.state == TaskState::Reported { TaskState::Ready } else { t.state };
                if let Some(i) = &a.instructions {
                    tt.instructions.push(i.clone());
                }
                if !a.refs.is_empty() {
                    tt.refs = a.refs.clone();
                }
                d.context.push(ctx(
                    ContextKind::Decision,
                    ContextStatus::Decided,
                    format!(
                        "{} reassigned {} from {} to {}.{evidence}",
                        title_of(&d.state, me),
                        t.title,
                        title_of(&d.state, &t.owner),
                        title_of(&d.state, &to)
                    ),
                    Some(&a.task),
                    &src,
                ));
            }
            Verdict::Cancel => {
                if matches!(t.state, TaskState::Working) {
                    return Err(format!(
                        "{} is being worked on; it can be cancelled when it reports",
                        a.task
                    ));
                }
                let reason = a.instructions.clone().unwrap_or_default();
                // Cancelling a coordination task cancels what is open under it.
                let mut stack = vec![a.task.clone()];
                while let Some(k) = stack.pop() {
                    let kids: Vec<String> = d.state.children(&k).map(|c| c.key.clone()).collect();
                    if let Some(tt) = d.state.task_mut(&k)
                        && !tt.state.is_final()
                    {
                        if tt.state == TaskState::Working {
                            return Err(format!(
                                "{k} is being worked on; it can be cancelled when it reports"
                            ));
                        }
                        tt.state = TaskState::Cancelled;
                        d.closed_tasks.push((k.clone(), false));
                    }
                    stack.extend(kids);
                }
                d.context.push(ctx(
                    ContextKind::Decision,
                    ContextStatus::Decided,
                    format!("Cancelled {}: {reason}", t.title),
                    Some(&a.task),
                    &src,
                ));
            }
        }
        d.changes.push(Change::Assessed {
            task: a.task.clone(),
            verdict: a.verdict,
            by: me.into(),
            text: a.instructions.clone(),
        });
    }
    // Interventions the supervisor asks the user for (ADR 0055): proposals only.
    for r in &dir.interventions {
        if d.state.reviewer_of(&r.task).as_deref() != Some(me) {
            return Err(format!("intervention on {}: it is not in your scope", r.task));
        }
        let req = intervene::Request {
            kind: r.kind,
            task: r.task.clone(),
            to: None,
            reason: r.reason.clone(),
            evidence: r.evidence.iter().cloned().collect(),
            condition: None,
            by: intervene::Requester::Supervisor { agent: me.to_owned() },
        };
        intervene::may_request(req.kind, &req.by).map_err(|e| format!("intervention on {}: {e}", r.task))?;
        // One that cannot be carried out now is noted, not the whole directive rejected.
        if let Err(e) = intervene::request(d, &req, now_ms) {
            d.context.push(ctx(
                ContextKind::Observation,
                ContextStatus::Verified,
                format!("Switchyard did not pass on the request to {} {}: {e}", r.kind.as_str(), r.task),
                Some(&r.task),
                "core",
            ));
        }
    }
    // Context notes.
    for n in &dir.context {
        if let Some(k) = &n.task
            && d.state.task(k).is_none()
        {
            return Err(format!("context note about {k}: no such task"));
        }
        d.context.push(NewContext {
            kind: n.kind,
            status: n.status.unwrap_or(ContextStatus::Claim),
            text: n.text.trim().into(),
            task: n.task.clone(),
            agent: None,
            source: src.clone(),
            supersedes: n.supersedes,
        });
    }
    if !dir.adjusted.is_empty() {
        d.context.push(ctx(
            ContextKind::Observation,
            ContextStatus::Verified,
            format!(
                "Switchyard applied {}'s directive; {}.",
                title_of(&d.state, me),
                dir.adjusted.join("; ")
            ),
            Some(&checkpoint.task),
            "core",
        ));
    }
    d.context.push(ctx(
        ContextKind::Progress,
        ContextStatus::Claim,
        dir.summary.trim().into(),
        Some(&checkpoint.task),
        &src,
    ));
    // Escalation.
    if let Some(e) = &dir.escalate {
        let boss = d.state.agent(me).and_then(|a| a.reports_to.clone());
        d.context.push(ctx(
            ContextKind::Escalation,
            ContextStatus::Claim,
            e.question.clone(),
            Some(&checkpoint.task),
            &src,
        ));
        match (e.to, boss) {
            (EscalateTo::Supervisor, Some(boss)) => {
                let home = d.state.home_task(&boss).unwrap_or_else(|| ROOT.into());
                d.state.enqueue(
                    &boss,
                    &home,
                    CheckpointItem::Escalated { from: me.into(), question: e.question.clone() },
                );
                d.changes.push(Change::Escalated {
                    by: me.into(),
                    to: EscalateTo::Supervisor,
                    question: e.question.clone(),
                });
            }
            _ => {
                d.state.question_from = Some(me.into());
                d.state.open_question = Some(e.question.clone());
                d.changes.push(Change::Escalated {
                    by: me.into(),
                    to: EscalateTo::User,
                    question: e.question.clone(),
                });
                wait(d, format!("{} asks you: {}", title_of(&d.state, me), e.question));
            }
        }
    }
    // Done.
    if dir.done {
        let home = checkpoint.task.clone();
        let open: Vec<String> =
            d.state.children(&home).filter(|c| !c.state.is_final()).map(|c| c.title.clone()).collect();
        if !open.is_empty() {
            return Err(format!(
                "your scope is not finished: {} still open (accept or cancel them first)",
                open.join(", ")
            ));
        }
        if d.state.children(&home).next().is_none() && !dir.tasks.is_empty() {
            return Err("done with new tasks in the same directive".into());
        }
        let summary = dir.summary.trim().to_owned();
        let tt = d.state.task_mut(&home).ok_or("missing task")?;
        tt.summary = Some(summary.clone());
        let parent = tt.parent.clone();
        match parent {
            None => {
                tt.state = TaskState::Accepted;
                d.closed_tasks.push((home.clone(), true));
                if let Some(a) = d.state.agent_mut(me) {
                    a.status = AgentStatus::Done;
                }
                d.state.status = OrgStatus::Done;
                d.state.final_summary = Some(summary.clone());
                d.state.reason = Some(summary.clone());
                d.changes.push(Change::Done { summary: summary.clone() });
                d.action = Action::Deliver { summary };
            }
            Some(p) => {
                // A sub-supervisor reports its finished scope; its own supervisor reviews it.
                tt.state = TaskState::Reported;
                if let Some(r) = d.state.reviewer_of(&home) {
                    let reported = CheckpointItem::Reported {
                        task: home.clone(),
                        outcome: WorkerOutcome::Delivered { summary },
                        evidence: Evidence::default(),
                    };
                    d.state.enqueue(&r, &p, reported);
                }
            }
        }
    } else if dir.tasks.is_empty() && dir.escalate.is_none() {
        let home = &checkpoint.task;
        let open_home =
            d.state.task(home).is_some_and(|t| !t.state.is_final() && t.state != TaskState::Reported);
        let kids: Vec<&OrgTask> = d.state.children(home).collect();
        let planning = checkpoint.items.contains(&CheckpointItem::Plan);
        let told_finished = checkpoint.items.contains(&CheckpointItem::ChildrenFinished);
        if planning && open_home && kids.is_empty() {
            return Err("a plan needs at least one task (or \"done\": true if nothing is needed)".into());
        }
        let busy =
            kids.iter().any(|k| !k.state.is_final()) || d.state.queue.iter().any(|c| c.supervisor == me);
        if told_finished && open_home && !busy {
            return Err(
                "every task in your scope is accepted or cancelled: add tasks, or say \"done\": true \
                        with a summary that names any outstanding issues"
                    .into(),
            );
        }
    }
    Ok(())
}

/// Starts whatever can run next, if nothing runs.
/// A review looks at finished work: it waits while other work in its area is
/// still open (a fix the lead added after the first review, say), unless that
/// work waits for the review. Work only the user can start (proposed) does not
/// hold it back.
fn review_waits(state: &OrgState, t: &OrgTask) -> bool {
    t.work == WorkKind::Review
        && t.parent.as_deref().is_some_and(|p| {
            state.children(p).any(|s| {
                s.key != t.key
                    && s.work != WorkKind::Review
                    && !s.state.is_final()
                    && s.state != TaskState::Proposed
                    && !s.depends_on.contains(&t.key)
            })
        })
}

fn schedule(d: &mut Decision, now_ms: i64) {
    if d.state.status != OrgStatus::Running || d.state.activity != Activity::Idle {
        return;
    }
    let l = d.state.limits.clone();
    let minutes = (now_ms - d.state.started_at_ms).max(0) / 60_000;
    if minutes >= i64::from(l.max_minutes) {
        return wait(
            d,
            format!(
                "the organization reached its time limit ({} minutes). Resume to continue for another {} minutes.",
                l.max_minutes, l.max_minutes
            ),
        );
    }
    if let Some(reason) = d.state.spent_budget() {
        return wait(d, reason);
    }
    // Tasks whose dependencies are accepted become ready (coordination: ready to plan).
    let accepted: BTreeSet<String> =
        d.state.tasks.iter().filter(|t| t.state == TaskState::Accepted).map(|t| t.key.clone()).collect();
    for t in d.state.tasks.iter_mut() {
        if t.state == TaskState::Waiting && t.depends_on.iter().all(|k| accepted.contains(k)) {
            t.state = if t.work == WorkKind::Coordination { TaskState::Planning } else { TaskState::Ready };
        }
    }
    // Planning and finished coordination tasks become checkpoints.
    let planning: Vec<(String, String)> = d
        .state
        .tasks
        .iter()
        .filter(|t| t.work == WorkKind::Coordination && t.state == TaskState::Planning)
        .map(|t| (t.owner.clone(), t.key.clone()))
        .collect();
    for (owner, key) in planning {
        let queued = d.state.queue.iter().any(|c| c.task == key && c.items.contains(&CheckpointItem::Plan));
        if !queued {
            d.state.enqueue(&owner, &key, CheckpointItem::Plan);
        }
    }
    let finished: Vec<(String, String)> = d
        .state
        .tasks
        .iter()
        .filter(|t| t.work == WorkKind::Coordination && t.state == TaskState::Delegated)
        .filter(|t| {
            let mut kids = d.state.children(&t.key).peekable();
            kids.peek().is_some() && kids.all(|c| c.state.is_final())
        })
        .map(|t| (t.owner.clone(), t.key.clone()))
        .collect();
    for (owner, key) in finished {
        let queued = d
            .state
            .queue
            .iter()
            .any(|c| c.task == key && c.items.contains(&CheckpointItem::ChildrenFinished));
        if !queued {
            d.state.enqueue(&owner, &key, CheckpointItem::ChildrenFinished);
        }
    }
    // A supervisor whose provider is back only at a known time waits (ADR 0049).
    let runnable =
        d.state.queue.iter().position(|c| d.state.agent_held_until(&c.supervisor, now_ms).is_none());
    if let Some(pos) = runnable {
        if let Some(reason) = d.state.spent_turns() {
            return wait(d, reason);
        }
        if d.state.turns_since_progress >= l.max_turns_without_progress {
            return wait(
                d,
                format!(
                    "{} supervision turns in a row accepted no work: the team may be going in circles. Read the \
                     decisions, then resume to let it continue, message the lead, or stop the team.",
                    d.state.turns_since_progress
                ),
            );
        }
        let checkpoint = d.state.queue.remove(pos);
        d.state.supervision_turns += 1;
        d.state.turns_since_progress += 1;
        if let Some(a) = d.state.agent_mut(&checkpoint.supervisor) {
            a.status = AgentStatus::Active;
        }
        d.state.activity = Activity::Supervising { checkpoint: checkpoint.clone() };
        d.state.supervising_session = None;
        d.action = Action::Supervise { checkpoint };
        return;
    }
    let next = d
        .state
        .tasks
        .iter()
        .find(|t| {
            t.state == TaskState::Ready
                && t.task_id.is_some()
                && !review_waits(&d.state, t)
                && d.state.agent_held_until(&t.owner, now_ms).is_none()
        })
        .map(|t| (t.key.clone(), t.owner.clone()));
    if let Some((key, owner)) = next {
        // Work for an agent whose provider is out goes to its supervisor
        // instead: starting it would only fail again.
        if let Some(p) = provider_of(&d.state, &owner)
            && let Some(o) = d.state.outage(&p, now_ms).cloned()
            && let Some(t) = d.state.task(&key).cloned()
        {
            let reason = format!(
                "not started: {p} is out ({}). Reassign the task to an agent on another provider, or wait",
                o.reason
            );
            if let Some(tt) = d.state.task_mut(&key) {
                tt.state = TaskState::Reported;
                tt.summary = Some(reason.clone());
            }
            if let (Some(r), Some(parent)) = (d.state.reviewer_of(&key), t.parent.clone()) {
                d.state.enqueue(
                    &r,
                    &parent,
                    CheckpointItem::Reported {
                        task: key.clone(),
                        outcome: WorkerOutcome::TurnFailed { reason, setback: None },
                        evidence: Evidence::default(),
                    },
                );
            }
            return schedule(d, now_ms);
        }
        if let Some(t) = d.state.task(&key)
            && t.turns >= l.max_task_turns
        {
            let last =
                t.summary.clone().map(|s| format!(" The last turn ended with: {s}")).unwrap_or_default();
            return wait(
                d,
                format!(
                    "\u{201c}{}\u{201d} was worked on {} times without being accepted: it may be going in circles.{last} \
                     Resume to allow one more attempt, message the lead (it decides from your message), or stop the team.",
                    t.title, t.turns
                ),
            );
        }
        let instructions = match d.state.task_mut(&key) {
            Some(t) => {
                t.state = TaskState::Working;
                t.turns += 1;
                t.current_instructions = std::mem::take(&mut t.instructions);
                t.current_instructions.clone()
            }
            None => Vec::new(),
        };
        if let Some(a) = d.state.agent_mut(&owner) {
            a.status = AgentStatus::Active;
        }
        d.state.activity = Activity::Working { task: key.clone(), agent: owner.clone(), interrupting: false };
        d.action = Action::Work { task: key, agent: owner, instructions };
        return;
    }
    // A waiting task that depends on cancelled work can never start: its
    // supervisor decides (cancel it or re-plan it), once per task.
    let dead: Vec<(String, String, Vec<String>)> = d
        .state
        .tasks
        .iter()
        .filter(|t| t.state == TaskState::Waiting && !d.state.dead_ends_reported.contains(&t.key))
        .filter_map(|t| {
            let cancelled: Vec<String> = t
                .depends_on
                .iter()
                .filter(|k| d.state.task(k).is_some_and(|x| x.state == TaskState::Cancelled))
                .cloned()
                .collect();
            (!cancelled.is_empty()).then(|| (t.key.clone(), t.title.clone(), cancelled))
        })
        .collect();
    if !dead.is_empty() {
        for (key, title, cancelled) in dead {
            d.state.dead_ends_reported.push(key.clone());
            let names: Vec<String> =
                cancelled.iter().map(|k| d.state.task(k).map_or(k.clone(), |t| t.title.clone())).collect();
            let text = format!(
                "\u{201c}{title}\u{201d} waits for cancelled work ({}), so it can never start: cancel it, or plan it again without that work.",
                names.join(", ")
            );
            d.context.push(ctx(
                ContextKind::Observation,
                ContextStatus::Verified,
                text.clone(),
                Some(&key),
                "core",
            ));
            if let Some(r) = d.state.reviewer_of(&key) {
                let home = d.state.task(&key).and_then(|t| t.parent.clone()).unwrap_or_else(|| ROOT.into());
                d.state.enqueue(&r, &home, CheckpointItem::Observed { task: key.clone(), text });
            }
        }
        if !d.state.queue.is_empty() {
            return schedule(d, now_ms);
        }
    }
    // Work waits for a provider that is back at a known time (ADR 0049).
    let held = d
        .state
        .queue
        .iter()
        .map(|c| c.supervisor.as_str())
        .chain(
            d.state
                .tasks
                .iter()
                .filter(|t| t.state == TaskState::Ready && t.task_id.is_some())
                .map(|t| t.owner.as_str()),
        )
        .filter_map(|a| d.state.agent_held_until(a, now_ms).map(|u| (u, a.to_owned())))
        .min();
    if let Some((until, agent)) = held {
        let p = provider_of(&d.state, &agent).unwrap_or_default();
        let why = d.state.outage(&p, now_ms).map(|o| o.reason.clone()).unwrap_or_default();
        return wait_for_provider(d, until, format!("Work waits for {p} to be back: {why}."), now_ms);
    }
    // Nothing can run, and the objective is not finished: say why.
    let root_done = d.state.task(ROOT).is_some_and(|t| t.state.is_final());
    let proposed: Vec<String> = d
        .state
        .tasks
        .iter()
        .filter(|t| t.state == TaskState::Proposed)
        .map(|t| format!("\u{201c}{}\u{201d}", t.title))
        .collect();
    // (A proposed interrupt belongs to a turn that has ended by now: it is withdrawn.)
    let awaiting: Vec<String> = intervene::awaiting(&d.state)
        .iter()
        .filter(|i| i.kind != intervene::Kind::Interrupt)
        .map(|i| {
            format!(
                "{} \u{201c}{}\u{201d}",
                i.kind.as_str(),
                d.state.task(&i.task).map_or(i.task.as_str(), |t| t.title.as_str())
            )
        })
        .collect();
    if !root_done && !awaiting.is_empty() {
        return wait(
            d,
            format!(
                "{INTERVENTIONS_WAIT}: {}. Approve or decline them in the team panel's Interventions section.",
                awaiting.join(", ")
            ),
        );
    }
    if !root_done && !proposed.is_empty() {
        return wait(
            d,
            format!(
                "The lead proposes new work outside the agreed plan: {}. Approve or decline it under Needs you.",
                proposed.join(", ")
            ),
        );
    }
    if !root_done {
        let stuck: Vec<String> = d
            .state
            .tasks
            .iter()
            .filter(|t| t.state == TaskState::Waiting)
            .map(|t| {
                let missing: Vec<&str> =
                    t.depends_on.iter().filter(|k| !accepted.contains(*k)).map(String::as_str).collect();
                format!("{} waits for {}", t.title, missing.join(", "))
            })
            .collect();
        let why = if stuck.is_empty() {
            "no work is ready and no supervisor has anything to review".to_owned()
        } else {
            stuck.join("; ")
        };
        wait(
            d,
            format!(
                "Nothing can run: {why}. Tell the lead how to continue (Ask the supervisor, or answer here), then resume; or stop the team."
            ),
        );
    }
}

/// Whether a goal check is due: work was accepted since the last one, or the
/// team has worked `interval_ms` since the last one (or since it started).
pub fn goal_check_due(state: &OrgState, now_ms: i64, interval_ms: i64) -> bool {
    if state.status != OrgStatus::Running || state.tasks.iter().all(|t| t.key == ROOT) {
        return false;
    }
    state.goal_due || now_ms - state.last_goal_check_ms.max(state.started_at_ms) >= interval_ms
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// `checkpoint` to ask again after its turn ended without an accepted directive:
/// with that turn's session as [`CheckpointItem::Unfinished`] when Core had
/// started one, so the next fresh session sees what it did. At most
/// [`recovery::MAX_UNFINISHED`] are kept (the newest); older ones are counted.
fn unfinished(state: &OrgState, checkpoint: &Checkpoint, why: &str) -> Checkpoint {
    let mut c = checkpoint.clone();
    let Some(session) = state.supervising_session else { return c };
    c.items.push(CheckpointItem::Unfinished { session, why: why.to_owned(), earlier: 0 });
    let kept: Vec<usize> = c
        .items
        .iter()
        .enumerate()
        .filter(|(_, i)| matches!(i, CheckpointItem::Unfinished { .. }))
        .map(|(n, _)| n)
        .collect();
    if kept.len() > recovery::MAX_UNFINISHED {
        let drop = kept.len() - recovery::MAX_UNFINISHED;
        let mut dropped = 0;
        for n in kept.iter().take(drop).rev() {
            if let CheckpointItem::Unfinished { earlier, .. } = c.items.remove(*n) {
                dropped += 1 + earlier;
            }
        }
        if let Some(CheckpointItem::Unfinished { earlier, .. }) =
            c.items.iter_mut().find(|i| matches!(i, CheckpointItem::Unfinished { .. }))
        {
            *earlier += dropped;
        }
    }
    c
}

#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
pub(crate) use tests as tests_support;
