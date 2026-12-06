//! Supervised intervention (ADR 0055): bounded actions on a team member's
//! work, each with who asked for it, why, its evidence, its consequences and
//! its authorization, recorded in the team's state and journaled with every
//! status change.
//!
//! Who may ask for what, and who authorizes it ([`authority`]):
//!
//! | requested by | interrupt | retry | cancel | reassign |
//! |---|---|---|---|---|
//! | the user (through Switchyard) | the user's request | the user's request | the user's request | the user's request |
//! | Switchyard, a repeating failing command (ADR 0054) | automatic | — | — | — |
//! | Switchyard, a stalled turn or a long command | the user approves | — | — | — |
//! | a supervisor (its directive) | — | the user approves | — | — |
//!
//! An agent's request is never an authorization: a supervisor only proposes.
//! A supervisor already cancels, corrects and reassigns work it reviews with
//! its own verdicts (ADR 0035); a retry is what its verdicts cannot do (it
//! lifts the correction limit and Core's mark that a provider is out).
//!
//! Every action is bounded and keeps the work: an interrupt stops the running
//! turn (files stay, the session can be resumed, the reviewer decides next),
//! a retry runs the task once more, a cancel or reassign is refused while the
//! task is being worked on. Nothing is deleted, no permission changes, no
//! approval is answered, nothing is merged or delivered.

use serde::{Deserialize, Serialize};

use super::{
    Activity, AgentKind, Change, CheckpointItem, ContextKind, ContextStatus, Decision, OrgState, OrgStatus,
    TaskState, WorkKind, ctx, provider_of, title_of,
};

/// Approved retries per task (each lifts Core's guards once).
pub const MAX_RETRIES_PER_TASK: u32 = 2;
/// Settled interventions kept in the state (the journal keeps every one).
const KEEP_SETTLED: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Stop the member's running turn; its reviewer decides what follows.
    Interrupt,
    /// Run the task once more, past the correction limit and a provider's
    /// out mark.
    Retry,
    /// Cancel the task and what is open under it.
    Cancel,
    /// Give the task to another specialist.
    Reassign,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::Retry => "retry",
            Self::Cancel => "cancel",
            Self::Reassign => "reassign",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Proposed; it waits for the user's decision.
    AwaitingApproval,
    /// Authorized and started; its effect is not confirmed yet (an interrupt
    /// until the turn has ended).
    Approved,
    /// Done: its effect is in the team's state.
    Executed,
    /// The user declined it.
    Rejected,
    /// It could not be carried out (`outcome` says why).
    Failed,
    /// Its condition no longer held when it was to be decided or carried out
    /// (the turn ended first, the task changed, the team stopped).
    Withdrawn,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingApproval => "awaiting_approval",
            Self::Approved => "approved",
            Self::Executed => "executed",
            Self::Rejected => "rejected",
            Self::Failed => "failed",
            Self::Withdrawn => "withdrawn",
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::AwaitingApproval | Self::Approved)
    }
}

/// What Switchyard saw on a running turn (ADR 0054).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    /// The same command failed again and again with nothing changed between.
    Repeating,
    /// No activity, no command running, no approval pending.
    Stalled,
    /// A command has run longer than the long-command threshold.
    LongCommand,
}

/// Who asked for an intervention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Requester {
    /// The user, through Switchyard's own methods.
    User,
    /// Switchyard, from what it saw on the running turn.
    Core { signal: Signal },
    /// A supervisor, in its directive (a proposal only).
    Supervisor { agent: String },
}

impl Requester {
    pub fn describe(&self, state: &OrgState) -> String {
        match self {
            Self::User => "the user".into(),
            Self::Core { .. } => "Switchyard".into(),
            Self::Supervisor { agent } => title_of(state, agent),
        }
    }
}

/// Who authorizes a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authority {
    /// The user asked for it: their request is the authorization.
    User,
    /// Switchyard's own bounded rule (the text names it).
    Automatic(String),
    /// It waits for the user's approval.
    NeedsUser,
}

/// The authorization table (module docs).
pub fn authority(kind: Kind, by: &Requester) -> Result<Authority, String> {
    match (by, kind) {
        (Requester::User, _) => Ok(Authority::User),
        (Requester::Core { signal: Signal::Repeating }, Kind::Interrupt) => Ok(Authority::Automatic(
            "Switchyard (automatic: the same command kept failing with nothing changed between the runs)"
                .into(),
        )),
        (Requester::Core { signal: Signal::Stalled | Signal::LongCommand }, Kind::Interrupt) => {
            Ok(Authority::NeedsUser)
        }
        (Requester::Supervisor { .. }, Kind::Retry) => Ok(Authority::NeedsUser),
        (Requester::Supervisor { .. }, k) => Err(format!(
            "a supervisor cannot request \"{}\": use your verdicts (cancel, correct, reassign) for work you review; \
             only \"retry\" is requested from the user",
            k.as_str()
        )),
        (Requester::Core { .. }, k) => {
            Err(format!("Switchyard does not request \"{}\" by itself", k.as_str()))
        }
    }
}

/// A request for an intervention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub kind: Kind,
    pub task: String,
    /// The new owner (`reassign`).
    pub to: Option<String>,
    pub reason: String,
    pub evidence: Vec<String>,
    /// What Switchyard saw, as a key: a request for a condition already
    /// handled (in any status) is not made again.
    pub condition: Option<String>,
    pub by: Requester,
}

/// One intervention and where it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intervention {
    pub id: u32,
    pub kind: Kind,
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub requested_by: Requester,
    pub reason: String,
    pub evidence: Vec<String>,
    /// What it does and what it keeps, shown before it is approved.
    pub consequences: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    /// For an interrupt: the task's turn it is about (`OrgTask::turns` then).
    /// A later turn of the same task is another turn: it never inherits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    pub status: Status,
    pub requested_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_ms: Option<i64>,
    /// `the user` or Switchyard's automatic rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    /// What happened (or why it did not).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// What the action does, in the user's terms.
fn consequences(state: &OrgState, kind: Kind, task: &str, to: Option<&str>) -> String {
    let Some(t) = state.task(task) else { return String::new() };
    let owner = title_of(state, &t.owner);
    let reviewer = state.reviewer_of(task).map_or_else(|| "the lead".into(), |r| title_of(state, &r));
    match kind {
        Kind::Interrupt => format!(
            "{owner}'s running turn on \u{201c}{}\u{201d} stops now, including any command it runs. The files it \
             changed stay in the workspace and its session is kept. {reviewer} reviews the interrupted work and \
             decides what follows; nothing is cancelled.",
            t.title
        ),
        Kind::Retry => {
            let out = provider_of(state, &t.owner)
                .filter(|p| state.unavailable.contains_key(p))
                .map(|p| format!(" Switchyard's mark that {p} is out is cleared; if it is still out, the turn fails again."))
                .unwrap_or_default();
            format!(
                "\u{201c}{}\u{201d} runs once more with {owner} when the team is running, past the correction and \
                 turn limits for this task (at most {MAX_RETRIES_PER_TASK} retries per task). It uses tokens and \
                 runs under the same permissions and approvals.{out}",
                t.title
            )
        }
        Kind::Cancel => format!(
            "\u{201c}{}\u{201d} and the work still open under it are cancelled. Their files stay in the workspace. \
             {reviewer} is told and re-plans without it.",
            t.title
        ),
        Kind::Reassign => format!(
            "\u{201c}{}\u{201d} moves from {owner} to {}; its history stays, and the next turn is {}'s.",
            t.title,
            title_of(state, to.unwrap_or_default()),
            title_of(state, to.unwrap_or_default())
        ),
    }
}

/// Whether the action can be carried out on the state as it is now.
fn precondition(state: &OrgState, kind: Kind, task: &str, to: Option<&str>) -> Result<(), String> {
    let Some(t) = state.task(task) else { return Err(format!("{task} is not a task of the team")) };
    if t.parent.is_none() {
        return Err("the objective itself cannot be the subject of an intervention".into());
    }
    if matches!(state.status, OrgStatus::Done | OrgStatus::Cancelled) {
        return Err(format!("the team is {}", state.status.as_str()));
    }
    if t.state.is_final() {
        return Err(format!("\u{201c}{}\u{201d} is already {}", t.title, t.state.as_str()));
    }
    let working = |k: &str| matches!(&state.activity, Activity::Working { task, .. } if task == k);
    // Its supervisor is deciding on it right now: its verdict would no longer fit.
    if kind != Kind::Interrupt
        && let Activity::Supervising { checkpoint } = &state.activity
        && checkpoint.items.iter().any(|i| matches!(i, CheckpointItem::Reported { task: k, .. } if k == task))
    {
        return Err(format!(
            "\u{201c}{}\u{201d} is being reviewed by its supervisor right now: try again when its turn ends",
            t.title
        ));
    }
    match kind {
        Kind::Interrupt => match &state.activity {
            Activity::Working { task: running, interrupting: false, .. } if running == task => Ok(()),
            Activity::Working { task: running, interrupting: true, .. } if running == task => {
                Err(format!("\u{201c}{}\u{201d}'s turn is already being interrupted", t.title))
            }
            _ => Err(format!("\u{201c}{}\u{201d} has no running turn", t.title)),
        },
        Kind::Retry => {
            if t.work == WorkKind::Coordination {
                return Err("a coordination task is not retried: its supervisor re-plans it".into());
            }
            if working(task) || t.state == TaskState::Working {
                return Err(format!("\u{201c}{}\u{201d} is being worked on", t.title));
            }
            if !matches!(t.state, TaskState::Reported | TaskState::Ready) {
                return Err(format!(
                    "\u{201c}{}\u{201d} is {}: only a task whose turn ended or that waits to run can be retried",
                    t.title,
                    t.state.as_str()
                ));
            }
            if t.retries >= MAX_RETRIES_PER_TASK {
                return Err(format!(
                    "\u{201c}{}\u{201d} was retried {} times, the limit: reassign or cancel it",
                    t.title, t.retries
                ));
            }
            Ok(())
        }
        Kind::Cancel => {
            let mut stack = vec![task.to_owned()];
            while let Some(k) = stack.pop() {
                if working(&k) || state.task(&k).is_some_and(|x| x.state == TaskState::Working) {
                    return Err(format!(
                        "\u{201c}{}\u{201d} is being worked on: interrupt the turn first",
                        title_of_task(state, &k)
                    ));
                }
                stack.extend(state.children(&k).map(|c| c.key.clone()));
            }
            Ok(())
        }
        Kind::Reassign => {
            let to = to.ok_or("a reassignment names the new owner")?;
            let Some(a) = state.agent(to) else { return Err(format!("{to} is not in the team")) };
            if a.kind != AgentKind::Specialist || t.work == WorkKind::Coordination {
                return Err(format!("{to} must be a specialist, and the task a work task"));
            }
            if t.owner == to {
                return Err(format!("\u{201c}{}\u{201d} is already {}'s", t.title, title_of(state, to)));
            }
            if working(task) || t.state == TaskState::Working {
                return Err(format!(
                    "\u{201c}{}\u{201d} is being worked on: interrupt the turn first",
                    t.title
                ));
            }
            Ok(())
        }
    }
}

/// One action the user could ask for on a task, and why Core would refuse it
/// now (`None`: it would be carried out). Shown by the member table (S6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserOption {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// What the user can ask for on `task` now: each kind with the reason the
/// same [`precondition`] that guards [`request`] would give, and the members
/// a reassignment may name. Never a promise: Core checks again when asked.
pub fn user_options(state: &OrgState, task: &str) -> (Vec<UserOption>, Vec<String>) {
    let refused = |kind, to| precondition(state, kind, task, to).err();
    let to: Vec<String> = state
        .agents
        .iter()
        .filter(|a| precondition(state, Kind::Reassign, task, Some(&a.key)).is_ok())
        .map(|a| a.key.clone())
        .collect();
    // With no possible owner: the reason another specialist gives (the task is
    // being worked on, already final, …), else that there is none.
    let owner = state.task(task).map(|t| t.owner.as_str());
    let reassign = to.is_empty().then(|| {
        state
            .agents
            .iter()
            .find(|a| a.kind == AgentKind::Specialist && Some(a.key.as_str()) != owner)
            .and_then(|a| precondition(state, Kind::Reassign, task, Some(&a.key)).err())
            .unwrap_or_else(|| "no other specialist in the team can take it".into())
    });
    let options = vec![
        UserOption { kind: Kind::Interrupt, refused: refused(Kind::Interrupt, None) },
        UserOption { kind: Kind::Retry, refused: refused(Kind::Retry, None) },
        UserOption { kind: Kind::Cancel, refused: refused(Kind::Cancel, None) },
        UserOption { kind: Kind::Reassign, refused: reassign },
    ];
    (options, to)
}

fn title_of_task(state: &OrgState, key: &str) -> String {
    state.task(key).map_or_else(|| key.to_owned(), |t| t.title.clone())
}

fn index(state: &OrgState, id: u32) -> Option<usize> {
    state.interventions.iter().position(|i| i.id == id)
}

/// Journals the record's status (once per decision: the event carries the
/// record as it is after the decision).
fn changed(d: &mut Decision, id: u32) {
    let c = Change::Intervention { id };
    if !d.changes.contains(&c) {
        d.changes.push(c);
    }
}

/// Records a request and, if it is authorized, carries it out. A request
/// already made (the same condition, or the same open action on the task) is
/// not recorded twice. Switchyard's own requests whose condition no longer
/// holds change nothing; anyone else's are refused with the reason.
pub(super) fn request(d: &mut Decision, req: &Request, now_ms: i64) -> Result<(), String> {
    let auth = authority(req.kind, &req.by)?;
    if let Some(c) = &req.condition
        && d.state.interventions.iter().any(|i| i.condition.as_ref() == Some(c))
    {
        return Ok(());
    }
    if let Some(open) = d.state.interventions.iter().find(|i| {
        i.status.is_open() && i.kind == req.kind && i.task == req.task && i.to.as_deref() == req.to.as_deref()
    }) {
        // The user asking for what is proposed is their approval of it.
        return match (open.status, &req.by) {
            (Status::AwaitingApproval, Requester::User) => authorize(d, open.id, "the user".into(), now_ms),
            _ => Ok(()),
        };
    }
    if let Err(e) = precondition(&d.state, req.kind, &req.task, req.to.as_deref()) {
        return if matches!(req.by, Requester::Core { .. }) { Ok(()) } else { Err(e) };
    }
    d.state.intervention_seq += 1;
    let id = d.state.intervention_seq;
    let record = Intervention {
        id,
        kind: req.kind,
        task: req.task.clone(),
        to: req.to.clone(),
        requested_by: req.by.clone(),
        reason: req.reason.trim().to_owned(),
        evidence: req.evidence.clone(),
        consequences: consequences(&d.state, req.kind, &req.task, req.to.as_deref()),
        condition: req.condition.clone(),
        turn: (req.kind == Kind::Interrupt).then(|| d.state.task(&req.task).map_or(0, |t| t.turns)),
        status: Status::AwaitingApproval,
        requested_ms: now_ms,
        decided_ms: None,
        decided_by: None,
        outcome: None,
    };
    d.state.interventions.push(record);
    match auth {
        Authority::NeedsUser => {
            changed(d, id);
            let who = req.by.describe(&d.state);
            let source = match &req.by {
                Requester::Supervisor { agent } => format!("agent:{agent}"),
                _ => "core".into(),
            };
            d.context.push(ctx(
                ContextKind::Decision,
                ContextStatus::Proposal,
                format!(
                    "{who} proposes to {} \u{201c}{}\u{201d}: {} It waits for the user's approval.",
                    req.kind.as_str(),
                    title_of_task(&d.state, &req.task),
                    req.reason.trim()
                ),
                Some(&req.task),
                &source,
            ));
            Ok(())
        }
        Authority::User => authorize(d, id, "the user".into(), now_ms),
        Authority::Automatic(rule) => authorize(d, id, rule, now_ms),
    }
}

/// The user's decision on a proposal. Deciding again the same way changes
/// nothing; deciding a settled one otherwise is refused.
pub(super) fn decide(d: &mut Decision, id: u32, approve: bool, now_ms: i64) -> Result<(), String> {
    let Some(i) = index(&d.state, id) else { return Err(format!("there is no intervention {id}")) };
    let rec = d.state.interventions[i].clone();
    match (rec.status, approve) {
        (Status::AwaitingApproval, _) => {}
        (Status::Approved | Status::Executed, true) | (Status::Rejected, false) => return Ok(()),
        (s, _) => return Err(format!("intervention {id} is already {}", s.as_str())),
    }
    if !approve {
        let r = &mut d.state.interventions[i];
        r.status = Status::Rejected;
        r.decided_ms = Some(now_ms);
        r.decided_by = Some("the user".into());
        changed(d, id);
        let text = format!(
            "The user declined to {} \u{201c}{}\u{201d} ({} proposed it).",
            rec.kind.as_str(),
            title_of_task(&d.state, &rec.task),
            rec.requested_by.describe(&d.state)
        );
        d.context.push(ctx(ContextKind::Decision, ContextStatus::Decided, text, Some(&rec.task), "user"));
        return Ok(());
    }
    authorize(d, id, "the user".into(), now_ms)
}

/// Carries out an authorized intervention on the state as it is now. If its
/// condition no longer holds (a race: the turn ended, the task changed), it
/// is withdrawn with the reason instead.
fn authorize(d: &mut Decision, id: u32, by: String, now_ms: i64) -> Result<(), String> {
    let Some(i) = index(&d.state, id) else { return Err(format!("there is no intervention {id}")) };
    let rec = d.state.interventions[i].clone();
    {
        let r = &mut d.state.interventions[i];
        r.decided_ms = Some(now_ms);
        r.decided_by = Some(by.clone());
    }
    let current_turn = d.state.task(&rec.task).map(|t| t.turns);
    let pre = match rec.turn {
        Some(n) if current_turn != Some(n) => Err("the turn it was about has ended".to_owned()),
        _ => precondition(&d.state, rec.kind, &rec.task, rec.to.as_deref()),
    };
    if let Err(why) = pre {
        let r = &mut d.state.interventions[i];
        r.status = Status::Withdrawn;
        r.outcome = Some(format!("not carried out: {why}"));
        changed(d, id);
        return Ok(());
    }
    let title = title_of_task(&d.state, &rec.task);
    let source = if by == "the user" { "user" } else { "core" };
    let reason = rec.reason.trim().trim_end_matches('.').to_owned();
    let (status, outcome) = match rec.kind {
        Kind::Interrupt => {
            let Activity::Working { agent, .. } = d.state.activity.clone() else {
                return Err("the turn is not running".into());
            };
            d.state.activity =
                Activity::Working { task: rec.task.clone(), agent: agent.clone(), interrupting: true };
            let text = format!(
                "{} interrupted {}'s turn on \u{201c}{title}\u{201d}: {reason}.{}",
                if source == "user" { "The user" } else { "Switchyard" },
                title_of(&d.state, &agent),
                rec.evidence.first().map(|e| format!(" Evidence: {e}")).unwrap_or_default()
            );
            d.context.push(ctx(
                ContextKind::Observation,
                ContextStatus::Verified,
                text.clone(),
                Some(&rec.task),
                source,
            ));
            if let Some(r) = d.state.reviewer_of(&rec.task) {
                let home = d.state.task(&rec.task).and_then(|t| t.parent.clone()).unwrap_or_default();
                d.state.enqueue(&r, &home, CheckpointItem::Observed { task: rec.task.clone(), text });
            }
            d.action = super::Action::Interrupt { task: rec.task.clone(), intervention: Some(id) };
            (Status::Approved, "the turn is being stopped".to_owned())
        }
        Kind::Retry => {
            let max_turns = d.state.limits.max_task_turns;
            let owner = d.state.task(&rec.task).map(|t| t.owner.clone()).unwrap_or_default();
            // An out mark without a known reset is lifted; a limit that resets at a
            // known time still holds (ADR 0049): the retry waits for it.
            if let Some(p) = provider_of(&d.state, &owner)
                && d.state.unavailable.get(&p).is_some_and(|o| o.until_ms.is_none())
            {
                d.state.unavailable.remove(&p);
            }
            forget_review(&mut d.state, &rec.task);
            if let Some(t) = d.state.task_mut(&rec.task) {
                t.state = TaskState::Ready;
                t.attempts = 0;
                t.retries += 1;
                t.turns = t.turns.min(max_turns.saturating_sub(1));
                t.instructions.push(format!(
                    "The user approved another attempt at this task ({reason}). Continue the task and end with the \
                     report block."
                ));
            }
            let text = format!("The user approved a retry of \u{201c}{title}\u{201d}: {reason}.");
            d.context.push(ctx(ContextKind::Decision, ContextStatus::Decided, text, Some(&rec.task), "user"));
            let when =
                if d.state.status == OrgStatus::Paused { "; it runs when the team is resumed" } else { "" };
            (Status::Executed, format!("\u{201c}{title}\u{201d} is ready to run again{when}"))
        }
        Kind::Cancel => {
            let mut stack = vec![rec.task.clone()];
            while let Some(k) = stack.pop() {
                let kids: Vec<String> = d.state.children(&k).map(|c| c.key.clone()).collect();
                if let Some(t) = d.state.task_mut(&k)
                    && !t.state.is_final()
                {
                    t.state = TaskState::Cancelled;
                    d.closed_tasks.push((k.clone(), false));
                }
                forget_review(&mut d.state, &k);
                stack.extend(kids);
            }
            let text = format!("The user cancelled \u{201c}{title}\u{201d}: {reason}.");
            d.context.push(ctx(
                ContextKind::Decision,
                ContextStatus::Decided,
                text.clone(),
                Some(&rec.task),
                "user",
            ));
            if let Some(r) = d.state.reviewer_of(&rec.task) {
                let home = d.state.task(&rec.task).and_then(|t| t.parent.clone()).unwrap_or_default();
                d.state.enqueue(&r, &home, CheckpointItem::Observed { task: rec.task.clone(), text });
            }
            (Status::Executed, format!("\u{201c}{title}\u{201d} and its open work are cancelled"))
        }
        Kind::Reassign => {
            let to = rec.to.clone().unwrap_or_default();
            let from = d.state.task(&rec.task).map(|t| t.owner.clone()).unwrap_or_default();
            forget_review(&mut d.state, &rec.task);
            if let Some(t) = d.state.task_mut(&rec.task) {
                t.owner = to.clone();
                t.attempts = 0;
                t.turns = 0;
                if t.state == TaskState::Reported {
                    t.state = TaskState::Ready;
                }
            }
            let text = format!(
                "The user reassigned \u{201c}{title}\u{201d} from {} to {}: {reason}.",
                title_of(&d.state, &from),
                title_of(&d.state, &to)
            );
            d.context.push(ctx(ContextKind::Decision, ContextStatus::Decided, text, Some(&rec.task), "user"));
            (Status::Executed, format!("\u{201c}{title}\u{201d} is {}'s now", title_of(&d.state, &to)))
        }
    };
    let r = &mut d.state.interventions[i];
    r.status = status;
    r.outcome = Some(outcome);
    changed(d, id);
    Ok(())
}

/// Core could not carry out an approved intervention.
pub(super) fn failed(d: &mut Decision, id: u32, error: &str) {
    let Some(i) = index(&d.state, id) else { return };
    if d.state.interventions[i].status != Status::Approved {
        return;
    }
    let task = d.state.interventions[i].task.clone();
    let r = &mut d.state.interventions[i];
    r.status = Status::Failed;
    r.outcome = Some(format!("failed: {error}"));
    changed(d, id);
    // The turn still runs: it can be interrupted again, and its reviewer is
    // not told of an interruption that did not happen.
    if let Activity::Working { task: t, agent, interrupting: true } = d.state.activity.clone()
        && t == task
    {
        d.state.activity = Activity::Working { task: t, agent, interrupting: false };
        for c in &mut d.state.queue {
            c.items.retain(|i| !matches!(i, CheckpointItem::Observed { task: k, .. } if *k == task));
        }
        d.state.queue.retain(|c| !c.items.is_empty());
    }
    let text = format!(
        "The interrupt of \u{201c}{}\u{201d}'s turn could not be carried out ({error}); the turn goes on.",
        title_of_task(&d.state, &task)
    );
    d.context.push(ctx(ContextKind::Observation, ContextStatus::Verified, text, Some(&task), "core"));
}

/// After every decision: an interrupt whose turn has ended is executed, a
/// proposal whose turn or task is gone is withdrawn, and a finished team
/// withdraws what is still open.
pub(super) fn settle(d: &mut Decision, ended: Option<&str>) {
    let finished = matches!(d.state.status, OrgStatus::Done | OrgStatus::Cancelled);
    let running = match &d.state.activity {
        Activity::Working { task, .. } => d.state.task(task).map(|t| (task.clone(), t.turns)),
        _ => None,
    };
    let how = ended.map(|e| format!(" ({e})")).unwrap_or_default();
    let mut touched = Vec::new();
    for r in &mut d.state.interventions {
        if !r.status.is_open() {
            continue;
        }
        // The turn an interrupt is about is no longer the one running (it
        // ended, or a new turn of the same task started in this decision).
        let turn_ended = r.kind == Kind::Interrupt
            && r.turn.is_some()
            && running.as_ref().is_none_or(|(k, n)| *k != r.task || Some(*n) != r.turn);
        if turn_ended {
            r.status = if r.status == Status::Approved { Status::Executed } else { Status::Withdrawn };
            r.outcome = Some(if r.status == Status::Executed {
                format!("the turn has ended{how}")
            } else {
                format!("the turn ended before a decision{how}")
            });
            touched.push(r.id);
        } else if finished {
            r.status = Status::Withdrawn;
            r.outcome = Some(format!("the team is {}", d.state.status.as_str()));
            touched.push(r.id);
        }
    }
    for id in touched {
        changed(d, id);
    }
    // Keep every open one, every one changed now (its event reads it), and
    // the latest settled ones.
    let now: Vec<u32> = d
        .changes
        .iter()
        .filter_map(|c| if let Change::Intervention { id } = c { Some(*id) } else { None })
        .collect();
    let keep = |i: &Intervention| i.status.is_open() || now.contains(&i.id);
    let settled = d.state.interventions.iter().filter(|i| !keep(i)).count();
    if settled > KEEP_SETTLED {
        let mut drop = settled - KEEP_SETTLED;
        d.state.interventions.retain(|i| {
            if drop > 0 && !keep(i) {
                drop -= 1;
                return false;
            }
            true
        });
    }
}

/// The reviewer no longer reviews `task`'s last report: the intervention
/// changed the task (its next checkpoint says how).
fn forget_review(state: &mut OrgState, task: &str) {
    for c in &mut state.queue {
        c.items.retain(|i| !matches!(i, CheckpointItem::Reported { task: k, .. } if k == task));
    }
    state.queue.retain(|c| !c.items.is_empty());
}

/// Whether a supervisor's intervention request is something it may ask for
/// at all (a refusal rejects its directive; a request that cannot be carried
/// out now is only noted).
pub(super) fn may_request(kind: Kind, by: &Requester) -> Result<(), String> {
    authority(kind, by).map(|_| ())
}

/// Proposals that wait for the user, for the team's wait reason.
pub fn awaiting(state: &OrgState) -> Vec<&Intervention> {
    state.interventions.iter().filter(|i| i.status == Status::AwaitingApproval).collect()
}
