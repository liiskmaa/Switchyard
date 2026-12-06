//! The stuck-work watchdog (ADR 0045), without I/O: from a snapshot of one
//! task's workflow or team, its open step and its recent history, decide
//! whether it is stuck, why, and what to do.
//!
//! Core gathers the snapshot from its own records (never from an agent's
//! say-so), runs [`check`] periodically, journals changes, and performs only
//! the safe [`Remedy`]s itself; everything else is shown to the operator.

use serde::{Deserialize, Serialize};

/// When something counts as stuck. [`Limits::default`] is what Core uses;
/// tests shorten them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Resumes that bounced back to the same wait within this long count.
    pub bounce_window_ms: i64,
    /// How many bounces make it stuck.
    pub bounces: usize,
    /// Only bounces this recent count.
    pub bounce_lookback_ms: i64,
    /// An active step whose session is gone for this long is orphaned.
    pub orphan_grace_ms: i64,
    /// No agent activity for this long while working (and no command running,
    /// no approval pending: ADR 0054).
    pub silent_ms: i64,
    /// A command running this long is named (it is never "silent").
    pub long_command_ms: i64,
    /// A pending approval this old gets a reminder.
    pub approval_wait_ms: i64,
    /// A question to the operator this old gets a reminder.
    pub question_wait_ms: i64,
    /// A team idle this long (waiting, or with nothing running) is stopped.
    pub idle_team_ms: i64,
    /// A wait for the user this old gets a diagnosis (ADR 0050).
    pub diagnose_after_ms: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            bounce_window_ms: 10_000,
            bounces: 2,
            bounce_lookback_ms: 30 * 60_000,
            orphan_grace_ms: 60_000,
            silent_ms: 20 * 60_000,
            long_command_ms: 2 * 3_600_000,
            approval_wait_ms: 10 * 60_000,
            question_wait_ms: 30 * 60_000,
            idle_team_ms: 48 * 3_600_000,
            diagnose_after_ms: 2 * 60_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// An engineering workflow.
    Workflow,
    /// An agent organization (team).
    Team,
}

/// A resume and what followed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resume {
    pub at_ms: i64,
    /// When it was waiting again, with which reason (none: it kept running).
    pub waiting_again: Option<(i64, String)>,
}

/// The task's open step, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenStep {
    pub key: String,
    /// The step's session is attached to a running process.
    pub session_alive: bool,
    /// When the step started (or its session last changed state).
    pub since_ms: i64,
    /// The latest agent activity of its session.
    pub last_activity_ms: Option<i64>,
    /// A command of the step's turn that runs now, with its start (the command
    /// ledger, ADR 0054): a long command is not silence.
    pub running_command: Option<(String, i64)>,
    /// The step's turn repeats a failing command with nothing changed between
    /// the runs (`organization::status::repeating`), described in one line.
    pub repeating: Option<String>,
}

/// What Core knows about one task's workflow or team now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub kind: Kind,
    /// `running`, `waiting`, `paused`, …
    pub status: String,
    pub reason: Option<String>,
    /// When the current wait began.
    pub waiting_since_ms: Option<i64>,
    /// A question to the operator is open.
    pub question: bool,
    pub open_step: Option<OpenStep>,
    /// The oldest pending approval of the task's sessions.
    pub oldest_approval_ms: Option<i64>,
    /// Recent resumes, oldest first.
    pub resumes: Vec<Resume>,
    /// A spent limit only the operator can lift (a team's cost, tokens or
    /// supervision turns; Resume grants more turns): no agent can act on it.
    pub spent_limit: Option<String>,
    /// Since when the work has not changed (its record's last update), when
    /// nothing runs and nothing is scheduled to continue it.
    pub idle_since_ms: Option<i64>,
}

/// Why the work is stuck.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    ResumeBounces,
    /// Resume bounces off a limit only the operator can raise.
    LimitReached,
    /// A team idle past its lifespan: Switchyard stops it.
    IdleTeam,
    OrphanedStep,
    SilentAgent,
    /// A command has run longer than `long_command_ms` (ADR 0054).
    LongCommand,
    /// The same command keeps failing with nothing changed between the runs.
    RepeatingCommand,
    ApprovalWaiting,
    QuestionWaiting,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ResumeBounces => "resume_bounces",
            Self::LimitReached => "limit_reached",
            Self::IdleTeam => "idle_team",
            Self::OrphanedStep => "orphaned_step",
            Self::SilentAgent => "silent_agent",
            Self::LongCommand => "long_command",
            Self::RepeatingCommand => "repeating_command",
            Self::ApprovalWaiting => "approval_waiting",
            Self::QuestionWaiting => "question_waiting",
        }
    }
}

/// What Core does by itself. Only these; everything else is the operator's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Remedy {
    /// Nothing automatic.
    None,
    /// A team: hand the reason to its lead (once per reason).
    TellLead(String),
    /// A workflow step whose session is gone: treat it as interrupted, so
    /// Resume runs it again (the same as after a Core restart).
    InterruptStep(String),
    /// A team idle past its lifespan: stop it as the user's Stop would (the
    /// task and its open subtasks are cancelled; the workspace and branch stay
    /// for Start again). Never deletes anything.
    StopTeam(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stuck {
    pub code: Code,
    /// One line for a list.
    pub title: String,
    /// What is wrong and what the operator can do.
    pub detail: String,
    pub since_ms: i64,
    pub remedy: Remedy,
}

fn minutes(ms: i64) -> i64 {
    (ms / 60_000).max(1)
}

/// The most important reason the task is stuck now, if it is.
pub fn check(s: &Snapshot, now_ms: i64, l: &Limits) -> Option<Stuck> {
    // 0. A team that has sat idle for its whole lifespan: whatever it waits
    // for, nobody came back to it.
    if s.kind == Kind::Team
        && let Some(since) = s.idle_since_ms
        && now_ms - since >= l.idle_team_ms
    {
        let hours = (now_ms - since) / 3_600_000;
        let why = format!("idle for {hours} h (the team lifespan is {} h)", l.idle_team_ms / 3_600_000);
        return Some(Stuck {
            code: Code::IdleTeam,
            title: format!("The team was {why}"),
            detail: format!(
                "Nothing happened in this team for {hours} hours{}. Switchyard stops it; its workspace and branch \
                 stay, so Start again can continue from its work.",
                s.reason.as_deref().map(|r| format!(" (it waited: \u{201c}{r}\u{201d})")).unwrap_or_default()
            ),
            since_ms: since,
            remedy: Remedy::StopTeam(format!("stopped by Switchyard: {why}")),
        });
    }
    // 1. A step whose agent is gone: nothing will ever report.
    if let Some(step) = &s.open_step
        && s.status == "running"
        && !step.session_alive
        && now_ms - step.since_ms >= l.orphan_grace_ms
    {
        let remedy = match s.kind {
            Kind::Workflow => Remedy::InterruptStep(step.key.clone()),
            Kind::Team => Remedy::None,
        };
        let detail = match s.kind {
            Kind::Workflow => format!(
                "The step {} is open but its agent session ended (a crash or a restart). Switchyard ends the step; \
                 resume to run it again.",
                step.key
            ),
            Kind::Team => format!(
                "The team's current turn ({}) has no running agent session (a crash, a restart, or a start that \
                 failed). Stop the team and start it again, or restart Core and resume: Core then settles the \
                 interrupted turn.",
                step.key
            ),
        };
        return Some(Stuck {
            code: Code::OrphanedStep,
            title: format!("{}'s agent is not running", step.key),
            detail,
            since_ms: step.since_ms,
            remedy,
        });
    }
    // 2. Resume keeps bouncing back to the same wait.
    let recent: Vec<&Resume> =
        s.resumes.iter().filter(|r| now_ms - r.at_ms <= l.bounce_lookback_ms).collect();
    let bounces: Vec<&(i64, String)> = recent
        .iter()
        .filter_map(|r| r.waiting_again.as_ref().filter(|(at, _)| at - r.at_ms <= l.bounce_window_ms))
        .collect();
    if s.status == "waiting"
        && let Some(reason) = s.reason.as_deref()
    {
        let same = bounces.iter().filter(|(_, why)| why == reason).count();
        if same >= l.bounces {
            let first = recent.first().map_or(now_ms, |r| r.at_ms);
            // Only the operator can lift a spent limit: handing it to the lead
            // would need a turn the team does not have.
            if let Some(limit) = &s.spent_limit {
                return Some(Stuck {
                    code: Code::LimitReached,
                    title: "The team's limit is used up".into(),
                    detail: format!(
                        "Resuming {same} times changed nothing: \u{201c}{limit}\u{201d} Only you can lift this: raise \
                         the limit in the project's team settings, then resume, or stop the team."
                    ),
                    since_ms: first,
                    remedy: Remedy::None,
                });
            }
            let (detail, remedy) = match s.kind {
                Kind::Team => (
                    format!(
                        "Resuming the team {same} times changed nothing: \u{201c}{reason}\u{201d} Switchyard handed this \
                         to the lead to decide; you can also tell it how to continue in Ask the supervisor."
                    ),
                    Remedy::TellLead(reason.to_owned()),
                ),
                Kind::Workflow => (
                    format!(
                        "Resuming {same} times changed nothing: \u{201c}{reason}\u{201d} Resume will not help here. Ask \
                         the supervisor to route the work, take the task over, or stop the workflow."
                    ),
                    Remedy::None,
                ),
            };
            return Some(Stuck {
                code: Code::ResumeBounces,
                title: "Resume doesn't help".into(),
                detail,
                since_ms: first,
                remedy,
            });
        }
    }
    // 3. Working, but making no progress Switchyard can see (ADR 0054): a
    // failing command repeated with nothing changed, a command running very
    // long, or silence. A running command or a pending approval is not silence.
    if let Some(step) = &s.open_step
        && s.status == "running"
        && step.session_alive
    {
        if let Some(what) = &step.repeating {
            return Some(Stuck {
                code: Code::RepeatingCommand,
                title: format!("{} repeats a failing command", step.key),
                detail: format!(
                    "{what} The agent may be in a loop. Open its session to see its output, send it a note, or \
                     interrupt it."
                ),
                since_ms: step.last_activity_ms.unwrap_or(step.since_ms),
                remedy: Remedy::None,
            });
        }
        if let Some((command, since)) = &step.running_command
            && now_ms - since >= l.long_command_ms
        {
            return Some(Stuck {
                code: Code::LongCommand,
                title: format!("{} has run a command for {} min", step.key, minutes(now_ms - since)),
                detail: format!(
                    "`{command}` is still running. A long command is not inactivity, and whether it hangs is not \
                     known: open the session to see its output, or interrupt the turn if it should have ended."
                ),
                since_ms: *since,
                remedy: Remedy::None,
            });
        }
        let last = step.last_activity_ms.unwrap_or(step.since_ms);
        if step.running_command.is_none() && s.oldest_approval_ms.is_none() && now_ms - last >= l.silent_ms {
            return Some(Stuck {
                code: Code::SilentAgent,
                title: format!("{} has been silent for {} min", step.key, minutes(now_ms - last)),
                detail:
                    "The agent shows no activity. Open its session to see what it is doing, send it a note, \
                         or interrupt it."
                        .into(),
                since_ms: last,
                remedy: Remedy::None,
            });
        }
    }
    // 4. Waiting for the operator for a long time.
    if let Some(at) = s.oldest_approval_ms
        && now_ms - at >= l.approval_wait_ms
    {
        return Some(Stuck {
            code: Code::ApprovalWaiting,
            title: format!("An approval has waited {} min", minutes(now_ms - at)),
            detail:
                "An agent is waiting for your approval; nothing moves until you decide (bottom-right panel)."
                    .into(),
            since_ms: at,
            remedy: Remedy::None,
        });
    }
    if s.question
        && s.status == "waiting"
        && let Some(at) = s.waiting_since_ms
        && now_ms - at >= l.question_wait_ms
    {
        return Some(Stuck {
            code: Code::QuestionWaiting,
            title: format!("A question has waited {} min", minutes(now_ms - at)),
            detail: "The agent asked you something and waits for your answer under Needs you.".into(),
            since_ms: at,
            remedy: Remedy::None,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 10 * 3_600_000;

    fn base(kind: Kind, status: &str) -> Snapshot {
        Snapshot {
            kind,
            status: status.into(),
            reason: None,
            waiting_since_ms: None,
            question: false,
            open_step: None,
            oldest_approval_ms: None,
            resumes: vec![],
            spent_limit: None,
            idle_since_ms: None,
        }
    }

    fn bounce(at: i64, reason: &str) -> Resume {
        Resume { at_ms: at, waiting_again: Some((at + 500, reason.into())) }
    }

    #[test]
    fn a_team_idle_past_its_lifespan_is_stopped_but_a_workflow_is_not() {
        let l = Limits::default();
        let mut s = base(Kind::Team, "waiting");
        s.reason = Some("waiting for your answer".into());
        s.idle_since_ms = Some(NOW - l.idle_team_ms + 60_000);
        assert_eq!(check(&s, NOW, &l), None, "47 h 59 min is not yet");
        s.idle_since_ms = Some(NOW - l.idle_team_ms);
        let st = check(&s, NOW, &l).unwrap();
        assert_eq!(st.code, Code::IdleTeam);
        assert!(matches!(st.remedy, Remedy::StopTeam(_)));
        assert!(st.detail.contains("workspace and branch"), "{}", st.detail);
        s.kind = Kind::Workflow;
        assert_ne!(check(&s, NOW, &l).map(|x| x.code), Some(Code::IdleTeam));
    }

    /// The real case of 2026-11-30: a team out of supervision turns was
    /// "handed to the lead", which needs the very turn it did not have. (Resume
    /// now grants more turns; a spent cost limit still bounces like that.)
    #[test]
    fn a_spent_limit_goes_to_the_operator_never_to_the_lead() {
        let why =
            "the organization reached its cost limit ($5.00). Raise it in the project settings to continue.";
        let mut s = base(Kind::Team, "waiting");
        s.reason = Some(why.into());
        s.spent_limit = Some(why.into());
        s.resumes = vec![bounce(NOW - 60_000, why), bounce(NOW - 30_000, why)];
        let st = check(&s, NOW, &Limits::default()).unwrap();
        assert_eq!(st.code, Code::LimitReached);
        assert_eq!(st.remedy, Remedy::None);
        assert!(st.detail.contains("raise the limit"), "{}", st.detail);
    }

    #[test]
    fn repeated_resumes_that_change_nothing_are_stuck() {
        let mut s = base(Kind::Team, "waiting");
        s.reason = Some("Nothing can run.".into());
        s.resumes = vec![bounce(NOW - 60_000, "Nothing can run.")];
        assert_eq!(check(&s, NOW, &Limits::default()), None, "once is not a pattern");
        s.resumes.push(bounce(NOW - 30_000, "Nothing can run."));
        let st = check(&s, NOW, &Limits::default()).unwrap();
        assert_eq!(st.code, Code::ResumeBounces);
        assert_eq!(st.remedy, Remedy::TellLead("Nothing can run.".into()));
        // A workflow gets no automatic remedy, only the honest options.
        s.kind = Kind::Workflow;
        let st = check(&s, NOW, &Limits::default()).unwrap();
        assert_eq!(st.remedy, Remedy::None);
        assert!(st.detail.contains("Resume will not help"));
        // Bounces with another reason, old ones, or resumes that kept running do not count.
        s.resumes = vec![
            bounce(NOW - 60_000, "something else"),
            bounce(NOW - 2 * 3_600_000, "Nothing can run."),
            Resume { at_ms: NOW - 10_000, waiting_again: None },
        ];
        assert_eq!(check(&s, NOW, &Limits::default()), None);
    }

    #[test]
    fn a_step_whose_agent_is_gone_is_interrupted_after_a_grace_period() {
        let mut s = base(Kind::Workflow, "running");
        s.open_step = Some(OpenStep {
            key: "implement#1".into(),
            session_alive: false,
            since_ms: NOW - 30_000,
            last_activity_ms: None,
            running_command: None,
            repeating: None,
        });
        assert_eq!(check(&s, NOW, &Limits::default()), None, "within the grace period");
        s.open_step.as_mut().unwrap().since_ms = NOW - 120_000;
        let st = check(&s, NOW, &Limits::default()).unwrap();
        assert_eq!(
            (st.code, st.remedy.clone()),
            (Code::OrphanedStep, Remedy::InterruptStep("implement#1".into()))
        );
        s.kind = Kind::Team;
        assert_eq!(check(&s, NOW, &Limits::default()).unwrap().remedy, Remedy::None);
    }

    #[test]
    fn silence_and_long_waits_are_reported() {
        let mut s = base(Kind::Workflow, "running");
        s.open_step = Some(OpenStep {
            key: "review#1".into(),
            session_alive: true,
            since_ms: NOW - 3_600_000,
            last_activity_ms: Some(NOW - 25 * 60_000),
            running_command: None,
            repeating: None,
        });
        let st = check(&s, NOW, &Limits::default()).unwrap();
        assert_eq!(st.code, Code::SilentAgent);
        assert!(st.title.contains("25 min"));
        s.open_step.as_mut().unwrap().last_activity_ms = Some(NOW - 60_000);
        assert_eq!(check(&s, NOW, &Limits::default()), None);
        s.oldest_approval_ms = Some(NOW - 12 * 60_000);
        assert_eq!(check(&s, NOW, &Limits::default()).unwrap().code, Code::ApprovalWaiting);
        let mut q = base(Kind::Workflow, "waiting");
        q.question = true;
        q.waiting_since_ms = Some(NOW - 45 * 60_000);
        assert_eq!(check(&q, NOW, &Limits::default()).unwrap().code, Code::QuestionWaiting);
        q.waiting_since_ms = Some(NOW - 5 * 60_000);
        assert_eq!(check(&q, NOW, &Limits::default()), None);
    }

    /// ADR 0054: a 25-minute test run and a 25-minute wait for an approval are
    /// not silence; a command past `long_command_ms` is named (no remedy), and a
    /// repeating failing command is its own finding.
    #[test]
    fn a_running_command_or_a_pending_approval_is_not_silence() {
        let l = Limits::default();
        let mut s = base(Kind::Team, "running");
        s.open_step = Some(OpenStep {
            key: "org:build#1".into(),
            session_alive: true,
            since_ms: NOW - 3_600_000,
            last_activity_ms: Some(NOW - 25 * 60_000),
            running_command: Some(("cargo test --workspace".into(), NOW - 25 * 60_000)),
            repeating: None,
        });
        assert_eq!(check(&s, NOW, &l), None, "a running test command is not silence");
        s.open_step.as_mut().unwrap().running_command = Some(("cargo test".into(), NOW - l.long_command_ms));
        let st = check(&s, NOW, &l).unwrap();
        assert_eq!((st.code, st.remedy.clone()), (Code::LongCommand, Remedy::None));
        assert!(st.detail.contains("not inactivity"), "{}", st.detail);
        // Waiting for an approval: the approval reminder, never "silent".
        s.open_step.as_mut().unwrap().running_command = None;
        s.oldest_approval_ms = Some(NOW - 5 * 60_000);
        assert_eq!(check(&s, NOW, &l), None, "a 5-minute approval wait is not silence yet");
        s.oldest_approval_ms = Some(NOW - 25 * 60_000);
        assert_eq!(check(&s, NOW, &l).unwrap().code, Code::ApprovalWaiting);
        // Nothing running and nothing pending: silent.
        s.oldest_approval_ms = None;
        assert_eq!(check(&s, NOW, &l).unwrap().code, Code::SilentAgent);
        s.open_step.as_mut().unwrap().repeating = Some("`pytest` failed 3 times.".into());
        let st = check(&s, NOW, &l).unwrap();
        assert_eq!((st.code, st.remedy), (Code::RepeatingCommand, Remedy::None));
    }
}
