//! The team's supervisory picture (ADR 0054), without I/O.
//!
//! Before a supervisor decides, Core gathers what its own records say about
//! each task's latest work (the command ledger of the member's session, its
//! approvals, whether its process runs, its turns' outcomes, the usage
//! account) into [`Facts`]. [`assess`] turns them, with the team's state, into
//! one [`TaskStatus`] per task and a prioritised list of what needs attention.
//! The same projection feeds the lead's prompt ([`render`]), `organizations.get`
//! and the watchdog ([`repeating`]). It is rebuilt from the records every time,
//! so it is the same after a restart, and it is never stored.
//!
//! Every statement carries its basis ([`Basis`]): a fact Switchyard recorded, a
//! member's claim, or an inference Switchyard drew from facts with a named
//! rule. Nothing here estimates progress or completion: a figure Switchyard
//! does not have is left out, never guessed.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::digest::{ReportState, report_state};
use super::{Activity, OrgState, TaskState};
use crate::usage::{Coverage, Totals, thousands};

/// How a tool call of the ledger ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOutcome {
    Succeeded,
    /// It ran and failed (a non-zero exit code, or the tool reported an error).
    Failed,
    /// Switchyard's policy or the user refused it.
    Rejected,
    /// Still running (the session is live).
    Running,
    /// No end was recorded and the session ended.
    Unfinished,
}

/// One tool call of a member's turn, from the command ledger (ADR 0051).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// What identifies a repeat: the command line, or the tool and its input.
    pub key: String,
    /// How it is shown: the command line (redacted), or the tool's name.
    pub label: String,
    pub outcome: CallOutcome,
    pub exit_code: Option<i64>,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    /// A file change (the adapter classifies the tool as writing, editing or
    /// deleting files).
    pub changes_files: bool,
    /// The workspace paths it changed, relative to the workspace.
    pub paths: Vec<String>,
    /// A shell command (it may change files without the ledger knowing).
    pub shell: bool,
}

/// What Core read about a task's latest work turn (its latest assignment).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkFacts {
    /// The calls of that turn, oldest first.
    pub calls: Vec<Call>,
    /// The turn's session process runs.
    pub session_alive: bool,
    /// When the turn started.
    pub started_ms: Option<i64>,
    /// The session's latest activity.
    pub last_activity_ms: Option<i64>,
    /// The oldest approval the session waits for.
    pub pending_approval_ms: Option<i64>,
    /// Turns on the task in a row, newest last, that ended without a usable
    /// result (the assignments Core marked failed).
    pub failed_turns_in_row: u32,
}

/// What Core gathered for one assessment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    pub now_ms: i64,
    /// By task key: tasks that had at least one work turn.
    pub work: BTreeMap<String, WorkFacts>,
    /// By agent key: the member's usage (ADR 0053).
    pub usage: BTreeMap<String, Totals>,
}

/// When a pattern counts. [`Thresholds::default`] is what Core uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    /// Working, with no activity, no running command and no approval pending
    /// for this long: stalled. The watchdog's `silent_ms`.
    pub silent_ms: i64,
    /// A command running this long is named as long-running (never stalled).
    pub long_command_ms: i64,
    /// The same command failing this many times in a row, with no file change
    /// and no successful command between them, is a loop.
    pub repeat_min: u32,
    /// Turns in a row without a usable result that need the supervisor.
    pub failed_turns_min: u32,
    /// A limit this many percent used is named.
    pub budget_warn_percent: u64,
    /// A working turn without a running process is "agent gone" only after
    /// this long (its session starts after the turn is committed). The
    /// watchdog's `orphan_grace_ms`.
    pub orphan_grace_ms: i64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            silent_ms: 20 * 60_000,
            long_command_ms: 2 * 3_600_000,
            repeat_min: 3,
            failed_turns_min: 2,
            budget_warn_percent: 80,
            orphan_grace_ms: 60_000,
        }
    }
}

/// What a statement rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// Switchyard's own records (journal, Git, approvals, processes, state).
    Fact,
    /// A member's own words (its report).
    Claim,
    /// Switchyard's rule applied to facts (the text names the rule).
    Inference,
}

impl Basis {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Claim => "claim",
            Self::Inference => "inference",
        }
    }
}

/// Where a task's work stands now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum WorkState {
    /// No work turn has run on it yet, and nothing holds it.
    NotStarted,
    /// Its dependencies are not accepted yet.
    WaitingOn {
        tasks: Vec<String>,
    },
    /// A dependency was cancelled: it cannot start as planned.
    DeadEnd {
        tasks: Vec<String>,
    },
    /// Its owner's provider is out (ADR 0049); `until_ms` when it said so.
    WaitingProvider {
        provider: String,
        until_ms: Option<i64>,
    },
    /// Waits for the user's approval of new scope (ADR 0046).
    Proposed,
    /// A member works on it and shows activity.
    Working {
        since_ms: i64,
    },
    /// A member works on it and a command runs: not inactivity.
    RunningCommand {
        command: String,
        since_ms: i64,
    },
    /// A member works on it and waits for an approval.
    WaitingApproval {
        since_ms: i64,
    },
    /// A member works on it, but nothing happened for `silent_ms`: no
    /// activity, no running command, no approval pending.
    Stalled {
        since_ms: i64,
    },
    /// The turn is open but its agent process does not run.
    AgentGone {
        since_ms: i64,
    },
    /// Its last turn ended; the supervisor reviews it next.
    Ended {
        report: ReportState,
    },
    /// A coordination task under way.
    Coordinating,
    Accepted,
    Cancelled,
}

/// A pattern Switchyard found in the facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Signal {
    /// The same command failed `count` times in a row, with no file change and
    /// no successful command between them (the run is still current).
    Repeating { command: String, count: u32, exit_codes: Vec<i64>, first_ms: i64, last_ms: i64 },
    /// Turns in a row ended without a usable result.
    FailedTurns { count: u32 },
    /// A command has run longer than `long_command_ms`.
    LongCommand { command: String, since_ms: i64 },
    /// Another open task's turns changed the same files.
    Overlap { task: String, paths: Vec<String> },
}

/// One task, as the supervisor needs to see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStatus {
    pub task: String,
    pub owner: String,
    pub state: WorkState,
    pub signals: Vec<Signal>,
    /// The latest activity Switchyard recorded for its work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_ms: Option<i64>,
    /// Commands in its latest turn, and how many failed.
    pub commands: u32,
    pub failed_commands: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Nothing moves until someone acts.
    Blocker,
    /// Work runs but makes no progress Switchyard can see.
    NoProgress,
    /// A failure, a spent or nearly spent limit.
    Warning,
}

/// Something the supervisor should look at, most important first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attention {
    pub severity: Severity,
    pub basis: Basis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub text: String,
}

/// The team's picture at `at_ms`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assessment {
    pub at_ms: i64,
    pub attention: Vec<Attention>,
    pub tasks: Vec<TaskStatus>,
}

/// The current run of a repeated failing command at the end of `calls`, if it
/// is `min` long or longer. A file change or any successful shell command ends
/// every run: the member changed something, or may have (a shell command can
/// edit files without the ledger knowing), so a test re-run after each fix, a
/// fix made with `sed`, or a command that succeeds every time is never a loop.
/// Reads and searches end nothing.
pub fn repeating(calls: &[Call], min: u32) -> Option<Signal> {
    // Per command: its failed runs since the last file change or successful command.
    let mut runs: BTreeMap<&str, Vec<&Call>> = BTreeMap::new();
    for c in calls {
        // A file change ends every run; so does another successful shell
        // command, which may have changed files (`sed -i`, a fix script)
        // without the ledger knowing. Reads and searches do not.
        if c.outcome == CallOutcome::Succeeded && (c.changes_files || c.shell) {
            runs.clear();
            continue;
        }
        match c.outcome {
            CallOutcome::Failed => runs.entry(c.key.as_str()).or_default().push(c),
            CallOutcome::Succeeded => {
                runs.remove(c.key.as_str());
            }
            CallOutcome::Rejected | CallOutcome::Running | CallOutcome::Unfinished => {}
        }
    }
    let (_, run) = runs
        .into_iter()
        .filter(|(_, r)| r.len() >= min as usize)
        .max_by_key(|(_, r)| (r.len(), r.last().map(|c| c.started_ms)))?;
    let first = run.first()?;
    let last = run.last()?;
    Some(Signal::Repeating {
        command: last.label.clone(),
        count: u32::try_from(run.len()).unwrap_or(u32::MAX),
        exit_codes: run.iter().filter_map(|c| c.exit_code).collect(),
        first_ms: first.started_ms,
        last_ms: last.ended_ms.unwrap_or(last.started_ms),
    })
}

/// One line for a [`Signal::Repeating`] (the watchdog's finding).
pub fn describe(s: &Signal) -> Option<String> {
    let Signal::Repeating { command, count, exit_codes, first_ms, last_ms } = s else { return None };
    Some(format!(
        "`{}` failed {count} times in a row{} {}, with no file change and no other successful command between them.",
        clip(command, 160),
        exit_text(exit_codes),
        span(*first_ms, *last_ms)
    ))
}

/// The command running at the end of `calls`, with its start.
pub fn running_command(calls: &[Call]) -> Option<(&str, i64)> {
    calls.iter().rev().find(|c| c.outcome == CallOutcome::Running).map(|c| (c.label.as_str(), c.started_ms))
}

fn work_state(
    state: &OrgState,
    key: &str,
    f: Option<&WorkFacts>,
    facts: &Facts,
    th: &Thresholds,
) -> WorkState {
    let Some(t) = state.task(key) else { return WorkState::NotStarted };
    let working = matches!(&state.activity, Activity::Working { task, .. } if task == key);
    if working {
        let f = f.cloned().unwrap_or_default();
        let since = f.started_ms.unwrap_or(facts.now_ms);
        // Core starts the session after committing the turn: within the grace
        // period a missing process is a start in progress, not a dead agent.
        if !f.session_alive && facts.now_ms - since < th.orphan_grace_ms {
            return WorkState::Working { since_ms: since };
        }
        if !f.session_alive {
            return WorkState::AgentGone { since_ms: f.last_activity_ms.unwrap_or(since) };
        }
        if let Some(at) = f.pending_approval_ms {
            return WorkState::WaitingApproval { since_ms: at };
        }
        if let Some((command, at)) = running_command(&f.calls) {
            return WorkState::RunningCommand { command: command.to_owned(), since_ms: at };
        }
        let last = f.last_activity_ms.unwrap_or(since).max(since);
        if facts.now_ms - last >= th.silent_ms {
            return WorkState::Stalled { since_ms: last };
        }
        return WorkState::Working { since_ms: since };
    }
    match t.state {
        TaskState::Accepted => return WorkState::Accepted,
        TaskState::Cancelled => return WorkState::Cancelled,
        TaskState::Proposed => return WorkState::Proposed,
        TaskState::Planning | TaskState::Delegated => return WorkState::Coordinating,
        TaskState::Reported | TaskState::Working => {
            return WorkState::Ended { report: report_state(state, key) };
        }
        TaskState::Waiting | TaskState::Ready => {}
    }
    let dead: Vec<String> = t
        .depends_on
        .iter()
        .filter(|d| state.task(d).is_some_and(|x| x.state == TaskState::Cancelled))
        .cloned()
        .collect();
    if !dead.is_empty() {
        return WorkState::DeadEnd { tasks: dead };
    }
    let open: Vec<String> = t
        .depends_on
        .iter()
        .filter(|d| state.task(d).is_some_and(|x| x.state != TaskState::Accepted))
        .cloned()
        .collect();
    if !open.is_empty() {
        return WorkState::WaitingOn { tasks: open };
    }
    if let Some(provider) = state.agent(&t.owner).map(|a| a.provider.clone())
        && let Some(o) = state.outage(&provider, facts.now_ms)
    {
        return WorkState::WaitingProvider { provider, until_ms: o.until_ms };
    }
    if t.last_turn.is_some() {
        return WorkState::Ended { report: report_state(state, key) };
    }
    WorkState::NotStarted
}

/// The team's picture: every task's state and signals, and what needs the
/// supervisor's attention, most important first.
pub fn assess(state: &OrgState, facts: &Facts, th: &Thresholds) -> Assessment {
    let mut tasks = Vec::new();
    let mut attention = Vec::new();
    let empty = WorkFacts::default();
    for t in state.tasks.iter().filter(|t| t.parent.is_some()) {
        let f = facts.work.get(&t.key);
        let ws = work_state(state, &t.key, f, facts, th);
        let w = f.unwrap_or(&empty);
        let mut signals = Vec::new();
        let open = !t.state.is_final();
        if open && let Some(s) = repeating(&w.calls, th.repeat_min) {
            signals.push(s);
        }
        if open && w.failed_turns_in_row >= th.failed_turns_min {
            signals.push(Signal::FailedTurns { count: w.failed_turns_in_row });
        }
        if let WorkState::RunningCommand { command, since_ms } = &ws
            && facts.now_ms - since_ms >= th.long_command_ms
        {
            signals.push(Signal::LongCommand { command: command.clone(), since_ms: *since_ms });
        }
        let failed = w.calls.iter().filter(|c| !c.changes_files && c.outcome == CallOutcome::Failed).count();
        tasks.push(TaskStatus {
            task: t.key.clone(),
            owner: t.owner.clone(),
            state: ws,
            signals,
            last_activity_ms: w
                .last_activity_ms
                .or(w.calls.last().map(|c| c.ended_ms.unwrap_or(c.started_ms))),
            commands: u32::try_from(w.calls.iter().filter(|c| !c.changes_files).count()).unwrap_or(u32::MAX),
            failed_commands: u32::try_from(failed).unwrap_or(u32::MAX),
        });
    }
    overlaps(state, facts, &mut tasks);
    for s in &tasks {
        attention.extend(attention_of(state, s, facts.now_ms, th));
    }
    attention.extend(budget(state, th));
    attention.sort_by_key(|a| (a.severity, a.basis));
    Assessment { at_ms: facts.now_ms, attention, tasks }
}

/// Files changed by the latest turns of two open tasks with different owners.
fn overlaps(state: &OrgState, facts: &Facts, tasks: &mut [TaskStatus]) {
    let changed: BTreeMap<&str, BTreeSet<&str>> = facts
        .work
        .iter()
        .filter(|(k, _)| state.task(k).is_some_and(|t| !t.state.is_final()))
        .map(|(k, w)| {
            let paths = w
                .calls
                .iter()
                .filter(|c| c.changes_files && c.outcome == CallOutcome::Succeeded)
                .flat_map(|c| c.paths.iter().map(String::as_str))
                .collect();
            (k.as_str(), paths)
        })
        .collect();
    for s in tasks.iter_mut() {
        let Some(mine) = changed.get(s.task.as_str()) else { continue };
        for (other, theirs) in &changed {
            let other_owner = state.task(other).map(|t| t.owner.as_str());
            if *other == s.task.as_str() || other_owner == Some(s.owner.as_str()) {
                continue;
            }
            let both: Vec<String> = mine.intersection(theirs).map(|p| (*p).to_owned()).collect();
            if !both.is_empty() {
                s.signals.push(Signal::Overlap { task: (*other).to_owned(), paths: both });
            }
        }
    }
}

fn attention_of(state: &OrgState, s: &TaskStatus, now: i64, th: &Thresholds) -> Vec<Attention> {
    let at = |severity, basis, text: String| Attention { severity, basis, task: Some(s.task.clone()), text };
    let who = format!("{} ({})", s.task, s.owner);
    let mut out = Vec::new();
    match &s.state {
        WorkState::DeadEnd { tasks } => out.push(at(
            Severity::Blocker,
            Basis::Fact,
            format!(
                "{who} depends on cancelled work ({}): it cannot start unless you change its dependencies, \
                 replace that work or cancel it.",
                tasks.join(", ")
            ),
        )),
        WorkState::AgentGone { since_ms } => out.push(at(
            Severity::Blocker,
            Basis::Fact,
            format!("{who}: its turn is open but the agent's process does not run (last activity {}).", when(*since_ms, now)),
        )),
        WorkState::Stalled { since_ms } => out.push(at(
            Severity::NoProgress,
            Basis::Inference,
            format!(
                "{who} shows no activity since {}: no command runs and no approval is pending (rule: working and \
                 silent for {} min).",
                when(*since_ms, now),
                (now - since_ms) / 60_000
            ),
        )),
        WorkState::Ended { report: ReportState::Blocked } => out.push(at(
            Severity::Blocker,
            Basis::Claim,
            format!("{who} reported that it cannot continue (its report's blocker)."),
        )),
        WorkState::Ended { report: ReportState::Waiting } => out.push(at(
            Severity::Blocker,
            Basis::Claim,
            format!("{who} asked a question and waits for the answer."),
        )),
        WorkState::Ended {
            report:
                r @ (ReportState::NoReport
                | ReportState::Unusable
                | ReportState::FailedBeforeReport
                | ReportState::Interrupted),
        } => out.push(at(Severity::Warning, Basis::Fact, format!("{who}: its last turn {}.", ended_text(*r)))),
        _ => {}
    }
    for sig in &s.signals {
        match sig {
            Signal::Repeating { command, count, exit_codes, first_ms, last_ms } => out.push(at(
                Severity::NoProgress,
                Basis::Inference,
                format!(
                    "{who} repeats a failing command: `{}` failed {count} times in a row{} {}, with no file change and \
                     no other successful command between them (rule: the same failing command {} or more times \
                     without a change).",
                    clip(command, 160),
                    exit_text(exit_codes),
                    span(*first_ms, *last_ms),
                    th.repeat_min
                ),
            )),
            Signal::FailedTurns { count } => out.push(at(
                Severity::NoProgress,
                Basis::Fact,
                format!("{who}: {count} turns in a row ended without a usable result."),
            )),
            Signal::LongCommand { command, since_ms } => out.push(at(
                Severity::Warning,
                Basis::Fact,
                format!(
                    "{who}: `{}` has run since {}. A long command is not inactivity; whether it hangs is not \
                     known.",
                    clip(command, 160),
                    when(*since_ms, now)
                ),
            )),
            Signal::Overlap { task, paths } => {
                // Named once, from the earlier task of the pair.
                if state.tasks.iter().position(|t| t.key == s.task) < state.tasks.iter().position(|t| &t.key == task) {
                    out.push(at(
                        Severity::Warning,
                        Basis::Inference,
                        format!(
                            "{} and {task} both changed {} (rule: open tasks of different members changing the same \
                             files may duplicate or conflict).",
                            s.task,
                            list(paths, 4)
                        ),
                    ));
                }
            }
        }
    }
    out
}

fn budget(state: &OrgState, th: &Thresholds) -> Vec<Attention> {
    let mut out = Vec::new();
    if let Some(spent) = state.spent_limit() {
        out.push(Attention { severity: Severity::Blocker, basis: Basis::Fact, task: None, text: spent });
        return out;
    }
    let u = &state.usage;
    if let Some(max) = state.limits.max_tokens
        && max > 0
        && u.total_tokens * 100 >= max * th.budget_warn_percent
    {
        let bound = if u.token_coverage() == Coverage::Partial { " (a lower bound)" } else { "" };
        out.push(Attention {
            severity: Severity::Warning,
            basis: Basis::Fact,
            task: None,
            text: format!(
                "The token limit is {}% used: {} of {} tokens measured{bound}.",
                u.total_tokens * 100 / max,
                thousands(u.total_tokens),
                thousands(max)
            ),
        });
    }
    if let (Some(max), Some(cost)) = (state.limits.max_cost_usd, u.estimated_cost_usd)
        && max > 0.0
        && cost * 100.0 >= max * th.budget_warn_percent as f64
    {
        out.push(Attention {
            severity: Severity::Warning,
            basis: Basis::Fact,
            task: None,
            text: format!(
                "The cost limit is {:.0}% used: ${cost:.2} of ${max:.2} (API-price estimates).",
                cost * 100.0 / max
            ),
        });
    }
    out
}

fn ended_text(r: ReportState) -> &'static str {
    match r {
        ReportState::NoReport => "ended without a structured report",
        ReportState::Unusable => "ended with a report block Switchyard could not use",
        ReportState::FailedBeforeReport => "failed before the member could report",
        ReportState::Interrupted => "was interrupted",
        _ => "ended",
    }
}

fn state_text(s: &WorkState, now: i64) -> String {
    match s {
        WorkState::NotStarted => "not started".into(),
        WorkState::WaitingOn { tasks } => format!("waits for {} to be accepted", tasks.join(", ")),
        WorkState::DeadEnd { tasks } => format!("blocked: depends on cancelled {}", tasks.join(", ")),
        WorkState::WaitingProvider { provider, until_ms } => match until_ms {
            Some(u) => format!("waits for {provider}, back at {}", clock(*u)),
            None => format!("waits for {provider}, which is out"),
        },
        WorkState::Proposed => "new scope, waits for the user's approval".into(),
        WorkState::Working { since_ms } => format!("working since {}", when(*since_ms, now)),
        WorkState::RunningCommand { command, since_ms } => {
            format!("running `{}` since {}", clip(command, 120), when(*since_ms, now))
        }
        WorkState::WaitingApproval { since_ms } => {
            format!("waits for an approval since {}", when(*since_ms, now))
        }
        WorkState::Stalled { since_ms } => format!("working, no activity since {}", when(*since_ms, now)),
        WorkState::AgentGone { .. } => "turn open, agent process not running".into(),
        WorkState::Ended { report } => match report {
            ReportState::Reported | ReportState::Incomplete => {
                format!("{} — its claims are unverified until you check them", report.as_str())
            }
            r => r.as_str().to_owned(),
        },
        WorkState::Coordinating => "coordination under way".into(),
        WorkState::Accepted => "accepted".into(),
        WorkState::Cancelled => "cancelled".into(),
    }
}

/// Bytes of a supervision prompt given to the team status section.
pub const STATUS_BUDGET: usize = 4 * 1024;

/// The "Team status" section of a supervision prompt: what needs attention,
/// then one line per member, within [`STATUS_BUDGET`] (what does not fit is
/// counted, never silently dropped). `scope` limits it to the tasks a
/// supervisor oversees.
pub fn render(
    a: &Assessment,
    state: &OrgState,
    scope: &BTreeSet<String>,
    usage: &BTreeMap<String, Totals>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    let attention: Vec<&Attention> =
        a.attention.iter().filter(|x| x.task.as_ref().is_none_or(|t| scope.contains(t))).collect();
    if attention.is_empty() {
        lines.push("Needs attention: nothing Switchyard can see.".into());
    } else {
        lines.push("Needs attention (most important first):".into());
        for x in attention {
            lines.push(format!("- [{}] {}", x.basis.as_str(), x.text));
        }
    }
    lines.push("Members:".into());
    let mut members: Vec<&str> = Vec::new();
    for s in a.tasks.iter().filter(|s| scope.contains(&s.task)) {
        if !members.contains(&s.owner.as_str()) {
            members.push(&s.owner);
        }
    }
    for m in members {
        let agent = state.agent(m);
        let mut line = format!(
            "- {m} ({}{}):",
            agent.map_or("?", |a| a.provider.as_str()),
            agent.and_then(|a| a.model.as_deref()).map(|x| format!(" {x}")).unwrap_or_default()
        );
        let mine: Vec<&TaskStatus> =
            a.tasks.iter().filter(|s| s.owner == m && scope.contains(&s.task)).collect();
        let shown: Vec<String> = mine
            .iter()
            .filter(|s| !matches!(s.state, WorkState::Accepted | WorkState::Cancelled))
            .map(|s| {
                let mut t = format!(" {} {}", s.task, state_text(&s.state, a.at_ms));
                if s.commands > 0 {
                    t.push_str(&format!(
                        " ({} commands in its last turn, {} failed)",
                        s.commands, s.failed_commands
                    ));
                }
                if let Some(at) = s.last_activity_ms
                    && !matches!(s.state, WorkState::Working { .. } | WorkState::RunningCommand { .. })
                {
                    t.push_str(&format!("; last activity {}", when(at, a.at_ms)));
                }
                t
            })
            .collect();
        let done = mine.len() - shown.len();
        line.push_str(&shown.join(";"));
        if done > 0 {
            line.push_str(&format!(
                "{}{done} task(s) accepted or cancelled",
                if shown.is_empty() { " " } else { "; " }
            ));
        }
        line.push_str(&format!("; {}.", usage_text(usage.get(m))));
        lines.push(line);
    }
    let mut out = String::from(
        "\n## Team status (Switchyard's assessment before your decision)\nEach line names its basis: [fact] Switchyard's \
         own records (journal, approvals, processes, Git, its state); [claim] a member's words; [inference] a named \
         Switchyard rule applied to facts. There are no progress percentages or completion estimates: what is not \
         known is not shown.\n",
    );
    let mut omitted = 0;
    for l in lines {
        if out.len() + l.len() + 1 > STATUS_BUDGET {
            omitted += 1;
            continue;
        }
        out.push_str(&l);
        out.push('\n');
    }
    if omitted > 0 {
        out.push_str(&format!("({omitted} more line(s) omitted for length.)\n"));
    }
    out
}

/// A member's usage (ADR 0053): measured, a lower bound, or unavailable; never 0
/// for a missing count.
pub fn usage_text(t: Option<&Totals>) -> String {
    let Some(t) = t else { return "no turns recorded".into() };
    let turns = t.ended();
    let mut s = match t.token_coverage() {
        Coverage::None => return "no turns recorded".into(),
        Coverage::Measured => format!("{} tokens measured in {turns} turn(s)", thousands(t.total_tokens)),
        Coverage::Partial => format!(
            "at least {} tokens in {turns} turn(s) ({} reported no counts)",
            thousands(t.total_tokens),
            t.turns_without_tokens
        ),
        Coverage::Unavailable => format!("tokens unavailable ({turns} turn(s) reported no counts)"),
    };
    if let Some(c) = t.estimated_cost_usd {
        s.push_str(&format!(", ${c:.2} API-price estimate"));
    }
    s
}

fn when(ms: i64, now: i64) -> String {
    let ago = (now - ms).max(0) / 60_000;
    format!("{} ({ago} min ago)", clock(ms))
}

/// "at HH:MM UTC", or "between HH:MM and HH:MM UTC".
fn span(first: i64, last: i64) -> String {
    let (a, b) = (clock(first), clock(last));
    if a == b { format!("at {a}") } else { format!("between {} and {b}", a.trim_end_matches(" UTC")) }
}

/// The UTC time of day of a Unix-ms timestamp.
pub fn clock(ms: i64) -> String {
    let s = ms.div_euclid(1000).rem_euclid(86_400);
    format!("{:02}:{:02} UTC", s / 3600, s % 3600 / 60)
}

fn exit_text(codes: &[i64]) -> String {
    let mut distinct: Vec<i64> = codes.to_vec();
    distinct.dedup();
    match distinct.as_slice() {
        [] => String::new(),
        [one] => format!(" (exit code {one})"),
        many => format!(" (exit codes {})", many.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")),
    }
}

fn list(items: &[String], max: usize) -> String {
    let mut s = items.iter().take(max).cloned().collect::<Vec<_>>().join(", ");
    if items.len() > max {
        s.push_str(&format!(" and {} more", items.len() - max));
    }
    s
}

fn clip(s: &str, max: usize) -> String {
    let line = s.lines().next().unwrap_or_default();
    match line.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None if line.len() < s.len() => format!("{line}…"),
        None => line.to_owned(),
    }
}
