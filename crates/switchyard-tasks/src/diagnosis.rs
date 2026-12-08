//! The diagnostician (ADR 0050), without I/O: when a workflow or team stops
//! and waits, an independent, read-only agent reads Core's records of what
//! happened and says why, with evidence, and which of the app's own actions
//! helps. This module decides when a diagnosis is due, renders the case file,
//! parses the answer, and decides which remedies Core may take by itself.
//!
//! A diagnosis is a claim: it never approves, completes, commits or answers
//! anything. Core takes at most the safe remedies ([`automatic`]): one Resume,
//! or the diagnosis handed to a team's lead. A suspected Switchyard bug comes
//! with a bug report for the user; nothing is patched at runtime.

use serde::{Deserialize, Serialize};

use crate::organization::{OrgState, ROOT};
use crate::watchdog::Kind;

pub const FENCE: &str = "```switchyard-diagnosis";
/// Diagnoses per task, in total: each costs an agent turn.
pub const MAX_PER_TASK: usize = 6;
/// Automatic Resumes per task, in total (one per distinct wait at most).
pub const MAX_AUTO_RESUMES: usize = 2;
const MAX_BLOCK: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// The AI provider: a usage limit, authentication, billing, an API error, a model.
    Provider,
    /// An agent's behaviour: invalid answers again and again, ignoring instructions, a loop.
    Agent,
    /// The task itself: unclear, contradictory, impossible, or missing what only the user knows.
    Task,
    /// The machine or repository: a missing tool, a failing command, a denied permission.
    Environment,
    /// Switchyard itself got it wrong (a limit too tight, a valid answer refused, a wait with no way out).
    Switchyard,
    Unknown,
}

impl Cause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Agent => "agent",
            Self::Task => "task",
            Self::Environment => "environment",
            Self::Switchyard => "switchyard",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Remedy {
    /// The cause is gone or was passing: running again should work.
    Resume,
    /// A team's lead can fix it by deciding differently (`message` goes to it).
    MessageLead,
    /// Only the user can (a decision, credentials, a limit, information).
    AskUser,
    /// Nothing can succeed; continuing only costs.
    Stop,
    None,
}

impl Remedy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resume => "resume",
            Self::MessageLead => "message_lead",
            Self::AskUser => "ask_user",
            Self::Stop => "stop",
            Self::None => "none",
        }
    }
}

/// What a suspected Switchyard bug looks like, for whoever fixes Switchyard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BugReport {
    pub title: String,
    #[serde(default)]
    pub observed: String,
    #[serde(default)]
    pub expected: String,
    /// How to reproduce it (the shape of the input, the sequence of events).
    #[serde(default)]
    pub reproduce: String,
}

/// The diagnostician's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnosis {
    pub cause: Cause,
    pub summary: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    pub remedy: Remedy,
    /// For the lead (`message_lead`) or the user (`ask_user`, `stop`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bug: Option<BugReport>,
}

/// A wait as Core sees it, to decide whether a diagnosis is due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait {
    pub kind: Kind,
    pub status: String,
    pub reason: Option<String>,
    /// When the current wait began.
    pub since_ms: Option<i64>,
    /// A question to the user is open: their answer is the way on.
    pub question: bool,
    /// The delivery stage: its own panel says what is the user's.
    pub delivery: bool,
    /// The wait ends by itself (a provider's reset time).
    pub scheduled: bool,
    /// A spent cost or token limit: only the user's settings help.
    pub spent_limit: bool,
}

/// The wait's reason without its counts, so "worked on 3 times" and "… 4
/// times" are the same wait, while a different task or cause is not.
pub fn signature(reason: &str) -> String {
    reason
        .split_whitespace()
        .map(|w| {
            if w.chars().any(|c| c.is_ascii_digit()) && !w.chars().any(char::is_alphabetic) { "N" } else { w }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether to diagnose this wait now: it waits for the user without a question
/// or a scheduled end, has lasted `after_ms`, was not diagnosed already, and the
/// task's budget of diagnoses is not spent. Returns the wait's signature.
pub fn due(
    w: &Wait,
    now: i64,
    after_ms: i64,
    last_signature: Option<&str>,
    diagnosed: usize,
) -> Option<String> {
    if w.status != "waiting" || w.question || w.delivery || w.scheduled || w.spent_limit {
        return None;
    }
    if diagnosed >= MAX_PER_TASK || w.since_ms.is_none_or(|s| now - s < after_ms) {
        return None;
    }
    let reason = w.reason.as_deref().map(str::trim).filter(|r| !r.is_empty())?;
    let sig = signature(reason);
    (last_signature != Some(sig.as_str())).then_some(sig)
}

/// What Core may do by itself with a diagnosis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Resume the workflow or team, as the user's Resume would.
    Resume,
    /// Hand this text to the team's lead (`organization::Input::Advise`).
    Advise(String),
}

/// The safe remedy Core takes by itself, if any: never Stop, never a question
/// for the user, at most [`MAX_AUTO_RESUMES`] Resumes per task.
pub fn automatic(d: &Diagnosis, kind: Kind, resumed: usize) -> Option<Act> {
    match d.remedy {
        Remedy::Resume if resumed < MAX_AUTO_RESUMES => Some(Act::Resume),
        Remedy::MessageLead if kind == Kind::Team => {
            let msg = d.message.as_deref().unwrap_or(&d.summary);
            Some(Act::Advise(format!(
                "Switchyard's diagnostician (an independent agent; check before relying on it) looked at why the team \
                 stopped: {} {msg}",
                d.summary
            )))
        }
        _ => None,
    }
}

/// The case file: everything the diagnostician sees, from Core's records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Case {
    pub team: bool,
    pub title: String,
    pub objective: String,
    pub status: String,
    pub reason: String,
    /// The workflow's or team's state, as text.
    pub state: String,
    /// The task's recent journal, oldest first, one line each.
    pub events: Vec<String>,
    /// The last things agents said: (who, text).
    pub turns: Vec<(String, String)>,
    /// The changes in the workspace (from Git).
    pub changes: String,
    pub resume_action: Option<String>,
}

/// A team's state for the case file: limits, use, agents and tasks.
pub fn team_state(s: &OrgState) -> String {
    let l = &s.limits;
    let mut out = format!(
        "status {}; supervision turns {} of {}; cost ${:.2}{}; tokens {}{}; supervision failures in a row {}; \
         turns since work was last accepted {} (limit {}); a task may take {} work turns\n",
        s.status.as_str(),
        s.supervision_turns,
        s.supervision_turn_budget(),
        s.cost_usd,
        l.max_cost_usd.map(|m| format!(" of ${m:.2}")).unwrap_or_default(),
        s.tokens,
        l.max_tokens.map(|m| format!(" of {m}")).unwrap_or_default(),
        s.supervision_failures,
        s.turns_since_progress,
        l.max_turns_without_progress,
        l.max_task_turns,
    );
    for (p, o) in &s.unavailable {
        out.push_str(&format!("provider {p} marked unavailable: {}\n", o.reason));
    }
    out.push_str("Agents:\n");
    for a in &s.agents {
        out.push_str(&format!(
            "- {} ({}, {}, {}{}, {})\n",
            a.key,
            a.title,
            a.provider,
            a.model.as_deref().unwrap_or("default model"),
            a.reports_to
                .as_deref()
                .map(|r| format!(", reports to {r}"))
                .unwrap_or_else(|| ", the lead".into()),
            a.status.as_str(),
        ));
    }
    out.push_str("Tasks:\n");
    for t in s.tasks.iter().filter(|t| t.key != ROOT) {
        out.push_str(&format!(
            "- {} \u{201c}{}\u{201d} ({}, owner {}, {}, {} turns, {} attempts, {} corrections){}\n",
            t.key,
            t.title,
            t.work.as_str(),
            t.owner,
            t.state.as_str(),
            t.turns,
            t.attempts,
            t.corrections,
            t.summary.as_deref().map(|x| format!(": {}", clip(x, 400))).unwrap_or_default(),
        ));
    }
    out
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

const PRIMER: &str = "\
## How Switchyard works (what you need to judge it)
Switchyard Core runs coding agents (Claude Code, Codex, Gemini) for the user. Every agent's answer is a claim; \
only Core and the user decide.
- An engineering workflow runs steps: coding, Core's test gate, review, reasoning (triage of findings and failed \
tests), then delivery (commit, validation, the user's approval of the merge). A step ends with the agent's \
`switchyard-report` block; Core checks it.
- A team (organization) has a lead supervisor and specialists. Supervisors answer with a `switchyard-org` directive \
(plan, assignments, assessments); Core validates it against the team and its limits and rejects what does not fit, \
telling the supervisor why. Specialists end their turns with a `switchyard-report` block.
- Limits bound a team: supervision turns (Resume grants a fresh batch), cost and tokens (only the user's settings \
raise them), work turns per task, and supervision turns without accepted work. Reaching one stops the team for the \
user.
- A provider's usage limit makes the work wait until the reset and continue by itself; authentication, billing and \
model errors wait for the user.
- \"Waiting\" means Core stopped and needs someone: the reason says why.
";

const RULES: &str = "\
## Your answer
The records above are Core's whole case file: answer from them in this one reply, without tools. Read a file only \
when a decisive fact is missing from them, at most a few, and never run builds, tests or other commands: each tool \
call costs another request with this whole prompt.
Find the root cause from the records above, not from what agents claim about themselves. Quote the evidence \
(an event, an error, a rejected answer and why). Then choose ONE remedy:
- resume: the cause was passing or is gone now; running again should work. Switchyard may resume by itself once.
- message_lead (teams only): the lead can fix it by deciding differently. Write what it should do in `message`; \
Switchyard sends it to the lead.
- ask_user: only the user can help (a decision, information, credentials, a limit). Write what they should do in \
`message`, naming an action the app has: Resume, message the lead, answer, change the project's settings, or stop.
- stop: nothing can succeed; continuing only costs money. Explain in `message`.
- none: nothing to do.
Causes: provider, agent, task, environment, switchyard, unknown. Choose `switchyard` when Switchyard itself is \
wrong: a limit too tight for reasonable work, a valid answer refused, a format detail that threw away work, a wait \
whose reason names no possible action, state that contradicts the journal. Then add `bug` with what you observed, \
what should have happened, and how to reproduce it: it goes to Switchyard's developers. Do not work around a \
Switchyard bug by asking the agents to make their work smaller.
You change nothing (this session is read-only), and never claim you did. Write a short plain-language summary \
for the user. End with exactly one block:
```switchyard-diagnosis
{\"cause\": \"provider|agent|task|environment|switchyard|unknown\", \"summary\": \"…\",
 \"evidence\": [\"…\"], \"remedy\": \"resume|message_lead|ask_user|stop|none\", \"message\": \"…\",
 \"bug\": {\"title\": \"…\", \"observed\": \"…\", \"expected\": \"…\", \"reproduce\": \"…\"}}
```
";

/// The diagnostician's prompt.
pub fn render_prompt(c: &Case) -> String {
    let mut p = String::from(
        "SWITCHYARD DIAGNOSIS\n\
         You are Switchyard's diagnostician. A piece of work stopped and waits; find out why and what helps. \
         You do not work on the task itself.\n\n",
    );
    p.push_str(PRIMER);
    p.push_str(&format!(
        "\n## The work\n{} \u{201c}{}\u{201d}\n\n{}\n",
        if c.team { "A team on the task" } else { "An engineering workflow on the task" },
        c.title,
        c.objective
    ));
    p.push_str(&format!(
        "\n## Where it stopped\nStatus: {}\nReason shown to the user: {}\n",
        c.status, c.reason
    ));
    if let Some(a) = &c.resume_action {
        p.push_str(&format!("Resume would: {a}\n"));
    }
    p.push_str(&format!("\n## State (from Core)\n{}\n", c.state));
    p.push_str("\n## Recent journal of the task (oldest first)\n");
    for e in &c.events {
        p.push_str(&format!("- {e}\n"));
    }
    if !c.turns.is_empty() {
        p.push_str("\n## What the agents said last (claims)\n");
        for (who, text) in &c.turns {
            p.push_str(&format!("### {who}\n{text}\n\n"));
        }
    }
    p.push_str(&format!("\n## Changes in the workspace (from Git)\n{}\n\n", c.changes));
    p.push_str(RULES);
    p
}

#[derive(Deserialize)]
struct Block {
    cause: Cause,
    summary: String,
    #[serde(default)]
    evidence: Vec<String>,
    remedy: Remedy,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    bug: Option<BugReport>,
}

/// Parses the last `switchyard-diagnosis` block. Lenient about form (a
/// misspelled tag, extra fields, a lead message on a workflow): a usable
/// diagnosis is not thrown away over a format detail.
pub fn parse(text: &str, kind: Kind) -> Result<Diagnosis, String> {
    let start = text
        .rfind(FENCE)
        .or_else(|| text.rfind("```switchyard"))
        .ok_or("the answer has no switchyard-diagnosis block")?;
    let after = &text[start + 3..];
    let body = &after[after.find('\n').ok_or("the block is not terminated")? + 1..];
    let json = body[..body.find("```").ok_or("the block is not terminated")?].trim();
    if json.len() > MAX_BLOCK {
        return Err("the block is too large".into());
    }
    let b: Block = serde_json::from_str(json).map_err(|e| e.to_string())?;
    if b.summary.trim().is_empty() {
        return Err("the summary is empty".into());
    }
    let message = b.message.map(|m| clip(m.trim(), 3000)).filter(|m| !m.is_empty());
    // A workflow has no lead: the message is for the user.
    let remedy = match b.remedy {
        Remedy::MessageLead if kind == Kind::Workflow => Remedy::AskUser,
        Remedy::MessageLead if message.is_none() => Remedy::AskUser,
        r => r,
    };
    let bug = b.bug.filter(|x| !x.title.trim().is_empty()).map(|x| BugReport {
        title: clip(x.title.trim(), 200),
        observed: clip(x.observed.trim(), 3000),
        expected: clip(x.expected.trim(), 2000),
        reproduce: clip(x.reproduce.trim(), 3000),
    });
    Ok(Diagnosis {
        cause: b.cause,
        summary: clip(b.summary.trim(), 2000),
        evidence: b
            .evidence
            .into_iter()
            .map(|e| clip(e.trim(), 600))
            .filter(|e| !e.is_empty())
            .take(12)
            .collect(),
        remedy,
        message,
        bug,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait() -> Wait {
        Wait {
            kind: Kind::Team,
            status: "waiting".into(),
            reason: Some("\u{201c}Assess\u{201d} was worked on 3 times without being accepted".into()),
            since_ms: Some(1_000),
            question: false,
            delivery: false,
            scheduled: false,
            spent_limit: false,
        }
    }

    #[test]
    fn a_wait_is_diagnosed_once_after_the_grace_and_within_the_budget() {
        let w = wait();
        assert_eq!(due(&w, 1_500, 1_000, None, 0), None, "too early");
        let sig = due(&w, 2_000, 1_000, None, 0).unwrap();
        assert_eq!(sig, "\u{201c}Assess\u{201d} was worked on N times without being accepted");
        // The same wait with a grown count is not diagnosed again; another one is.
        assert_eq!(due(&w, 2_000, 1_000, Some(&sig), 1), None);
        let other = Wait { reason: Some("the directive was rejected 3 times".into()), ..w.clone() };
        assert!(due(&other, 2_000, 1_000, Some(&sig), 1).is_some());
        assert_eq!(due(&w, 2_000, 1_000, None, MAX_PER_TASK), None, "budget spent");
        for skip in [
            Wait { status: "running".into(), ..w.clone() },
            Wait { question: true, ..w.clone() },
            Wait { delivery: true, ..w.clone() },
            Wait { scheduled: true, ..w.clone() },
            Wait { spent_limit: true, ..w.clone() },
            Wait { reason: Some("  ".into()), ..w.clone() },
            Wait { since_ms: None, ..w.clone() },
        ] {
            assert_eq!(due(&skip, 9_000, 1_000, None, 0), None, "{skip:?}");
        }
        // Words with digits and letters (a step key, a commit) stay.
        assert_ne!(signature("org:review#4 failed"), signature("org:review#5 failed"));
    }

    #[test]
    fn answers_are_parsed_leniently_but_never_invent_a_lead() {
        let t = "Looked.\n```switchyard-diagnosis\n{\"cause\": \"switchyard\", \"summary\": \"The report was refused over a misplaced field.\", \"evidence\": [\"task.assignment_failed: only a proposal can propose subtasks\"], \"remedy\": \"message_lead\", \"message\": \"Accept the findings from the last report.\", \"bug\": {\"title\": \"Misplaced field rejects a whole report\", \"observed\": \"o\", \"expected\": \"e\", \"reproduce\": \"r\"}, \"confidence\": 0.8}\n```";
        let d = parse(t, Kind::Team).unwrap();
        assert_eq!((d.cause, d.remedy), (Cause::Switchyard, Remedy::MessageLead));
        assert_eq!(d.bug.as_ref().unwrap().title, "Misplaced field rejects a whole report");
        // A workflow has no lead: the message is for the user.
        assert_eq!(parse(t, Kind::Workflow).unwrap().remedy, Remedy::AskUser);
        // A misspelled tag is read.
        let typo = "```switchyard-diag\n{\"cause\": \"provider\", \"summary\": \"Usage limit.\", \"remedy\": \"resume\"}\n```";
        assert_eq!(parse(typo, Kind::Workflow).unwrap().remedy, Remedy::Resume);
        for bad in [
            "no block",
            "```switchyard-diagnosis\n{\"cause\": \"provider\", \"summary\": \" \", \"remedy\": \"resume\"}\n```",
            "```switchyard-diagnosis\n{\"cause\": \"provider\", \"summary\": \"x\", \"remedy\": \"approve\"}\n```",
            "```switchyard-diagnosis\n{\"cause\": \"provider\", \"summary\": \"x\", \"remedy\": \"resume\"}",
        ] {
            assert!(parse(bad, Kind::Team).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_safe_remedies_are_automatic() {
        let d = |remedy| Diagnosis {
            cause: Cause::Agent,
            summary: "The lead keeps planning a file that does not exist.".into(),
            evidence: vec![],
            remedy,
            message: Some("Drop the plan for missing.rs.".into()),
            bug: None,
        };
        assert_eq!(automatic(&d(Remedy::Resume), Kind::Workflow, 0), Some(Act::Resume));
        assert_eq!(automatic(&d(Remedy::Resume), Kind::Team, MAX_AUTO_RESUMES), None);
        let Some(Act::Advise(text)) = automatic(&d(Remedy::MessageLead), Kind::Team, 0) else { panic!() };
        assert!(text.contains("independent agent") && text.contains("missing.rs"), "{text}");
        for r in [Remedy::AskUser, Remedy::Stop, Remedy::None] {
            assert_eq!(automatic(&d(r), Kind::Team, 0), None);
        }
        assert_eq!(automatic(&d(Remedy::MessageLead), Kind::Workflow, 0), None);
    }

    #[test]
    fn the_prompt_carries_the_case_and_the_rules() {
        let c = Case {
            team: true,
            title: "Assess compliance".into(),
            objective: "Check the bookkeeping law.".into(),
            status: "waiting".into(),
            reason: "worked on 3 times".into(),
            state: "status waiting".into(),
            events: vec!["06:01 organization.directive_rejected: too large".into()],
            turns: vec![("lead".into(), "I planned it.".into())],
            changes: "No changes yet.".into(),
            resume_action: Some("allow one more attempt".into()),
        };
        let p = render_prompt(&c);
        for want in [
            "SWITCHYARD DIAGNOSIS",
            "Assess compliance",
            "directive_rejected",
            "I planned it.",
            "allow one more attempt",
            "switchyard-diagnosis",
            "read-only",
            "Do not work around",
            "answer from them in this one reply, without tools",
        ] {
            assert!(p.contains(want), "{want}");
        }
    }
}
