//! Member reports for supervisors (ADR 0052).
//!
//! A supervisor used to see one line of a member's work: its report's summary.
//! Core now builds a [`ReportDigest`] for each task in the supervisor's scope
//! from three records it keeps itself:
//! - the stored report (the member's claims, already redacted, ADR 0051);
//! - the command ledger of the member's session (what Switchyard saw run);
//! - Git (files changed).
//!
//! The prompt shows the digests of newly reported work within a byte budget
//! and names what it left out. The full digest is written to a file in the
//! workspace's briefing folder, which the read-only supervisor can open.
//! Nothing here is stored twice: Core rebuilds the digests from its records
//! before every supervision turn, so they are the same after a restart.

use serde::{Deserialize, Serialize};

use super::{Activity, OrgState, TaskState, WorkerOutcome};
use crate::report::{ClaimedOutcome, Report};

/// How a member's last turn on a task ended, as far as its report goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEnd {
    /// A usable report (work, findings, a proposal or a review).
    Reported,
    /// A usable report that lacks the detail its kind needs: only a summary,
    /// or findings without evidence ([`report_gaps`]).
    Incomplete,
    /// The member asked a question and waits for the answer.
    Question,
    /// The member reported that it cannot continue.
    Blocker,
    /// The member's final message had a report block Switchyard could not use
    /// (invalid JSON, a wrong kind, not closed).
    Unusable,
    /// The turn ended without a report block (or the session ended early).
    NoReport,
    /// The turn failed before the member could report (its provider).
    FailedBeforeReport,
    /// Switchyard interrupted the turn (an observation).
    Interrupted,
}

/// The reason prefix of [`WorkerOutcome::Failed`] for a report Switchyard
/// could not use (set by Core; any other `Failed` ended without a report).
pub const UNUSABLE_PREFIX: &str = "no usable report";

/// The reason prefix of [`WorkerOutcome::Failed`] for a turn that ended
/// normally without a report block (set by Core).
pub const NO_REPORT_PREFIX: &str = "no report block";

impl TurnEnd {
    /// How a turn with `outcome` ended; `incomplete` is whether its report
    /// has [`report_gaps`] (Core reads it from the stored report).
    pub fn of(outcome: &WorkerOutcome, incomplete: bool) -> Self {
        match outcome {
            WorkerOutcome::Delivered { .. }
            | WorkerOutcome::Reviewed { .. }
            | WorkerOutcome::Challenge { .. } => {
                if incomplete {
                    Self::Incomplete
                } else {
                    Self::Reported
                }
            }
            WorkerOutcome::Question { .. } => Self::Question,
            WorkerOutcome::Blocker { .. } => Self::Blocker,
            WorkerOutcome::Failed { reason } if reason.starts_with(UNUSABLE_PREFIX) => Self::Unusable,
            WorkerOutcome::Failed { .. } => Self::NoReport,
            WorkerOutcome::TurnFailed { .. } => Self::FailedBeforeReport,
            WorkerOutcome::Interrupted { .. } => Self::Interrupted,
        }
    }
}

/// Where a member's work on a task stands, as a supervisor needs to know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportState {
    /// No work turn has ended on the task yet.
    NotStarted,
    /// A member works on it now.
    Working,
    Reported,
    /// The member reported, but its report block lacks detail ([`report_gaps`]).
    Incomplete,
    /// The member asked a question and waits for the answer.
    Waiting,
    Blocked,
    /// The member's report block was there, but Switchyard could not use it.
    Unusable,
    /// The turn ended without a report block.
    NoReport,
    /// The turn failed before the member could report.
    FailedBeforeReport,
    Interrupted,
    Cancelled,
}

impl ReportState {
    /// The wire name (`organizations.get`).
    pub fn code(self) -> &'static str {
        match self {
            Self::NotStarted => "not_started",
            Self::Working => "working",
            Self::Reported => "reported",
            Self::Incomplete => "incomplete",
            Self::Waiting => "waiting",
            Self::Blocked => "blocked",
            Self::Unusable => "unusable",
            Self::NoReport => "no_report",
            Self::FailedBeforeReport => "failed_before_report",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }

    /// For prompts.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotStarted => "not started",
            Self::Working => "working",
            Self::Reported => "reported",
            Self::Incomplete => "incomplete structured report",
            Self::Waiting => "waiting for an answer",
            Self::Blocked => "blocked",
            Self::Unusable => "unusable report block",
            Self::NoReport => "finished without a structured report",
            Self::FailedBeforeReport => "failed before reporting",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The report state of `task`: the task's own state first (being worked on,
/// cancelled), then how its last turn ended.
pub fn report_state(state: &OrgState, task: &str) -> ReportState {
    let Some(t) = state.task(task) else { return ReportState::NotStarted };
    if matches!(&state.activity, Activity::Working { task: running, .. } if running == task) {
        return ReportState::Working;
    }
    if t.state == TaskState::Cancelled {
        return ReportState::Cancelled;
    }
    match t.last_turn {
        None => ReportState::NotStarted,
        Some(TurnEnd::Reported) => ReportState::Reported,
        Some(TurnEnd::Incomplete) => ReportState::Incomplete,
        Some(TurnEnd::Question) => ReportState::Waiting,
        Some(TurnEnd::Blocker) => ReportState::Blocked,
        Some(TurnEnd::Unusable) => ReportState::Unusable,
        Some(TurnEnd::NoReport) => ReportState::NoReport,
        Some(TurnEnd::FailedBeforeReport) => ReportState::FailedBeforeReport,
        Some(TurnEnd::Interrupted) => ReportState::Interrupted,
    }
}

/// A command Switchyard saw a member run (its command ledger, ADR 0051).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandFact {
    pub command: String,
    /// `succeeded`, `failed`, `rejected`, `running` or `unfinished`.
    pub status: String,
    pub exit_code: Option<i64>,
    pub duration_ms: Option<u64>,
    /// The end of a failed command's output (Core sets it only for failed
    /// commands, redacted and at most [`OUTPUT_TAIL`] characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<OutputTail>,
}

/// The end of a command's output, as Switchyard's ledger recorded it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputTail {
    /// `stderr` or `output` (the provider's combined or standard output).
    pub source: String,
    pub text: String,
    /// Whether the start was cut (here or by the ledger).
    pub cut: bool,
}

/// Characters of a failed command's output kept, from its end.
pub const OUTPUT_TAIL: usize = 1200;
/// Failed commands whose output a digest shows (newest first), and the
/// characters of output all of them may use together.
pub const MAX_TAILS: usize = 5;
pub const TAILS_BUDGET: usize = 4000;

/// The end of `text` in at most `max` characters, from a line start when one
/// is near; `None` for blank output.
pub fn output_tail(source: &str, text: &str, ledger_cut: bool, max: usize) -> Option<OutputTail> {
    let text = text.trim_end();
    if text.trim().is_empty() {
        return None;
    }
    let count = text.chars().count();
    if count <= max {
        return Some(OutputTail { source: source.to_owned(), text: text.to_owned(), cut: ledger_cut });
    }
    let tail: String = text.chars().skip(count - max).collect();
    let tail = match tail.find('\n') {
        Some(i) if i < max / 4 => tail[i + 1..].to_owned(),
        _ => tail,
    };
    Some(OutputTail { source: source.to_owned(), text: tail, cut: true })
}

/// The member's final message, outside its report block (claims, redacted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalMessage {
    pub text: String,
    /// Whether it was cut (here, or by the journal's bound).
    pub cut: bool,
}

/// Characters of a final message kept for the report file, and shown in a
/// prompt.
pub const FINAL_MESSAGE_MAX: usize = 16_000;
pub const FINAL_MESSAGE_BRIEF: usize = 6_000;

/// The final message of a turn without its `switchyard-report` block, at most
/// `max` characters; `None` when nothing else is in it.
pub fn final_message(text: &str, journal_cut: bool, max: usize) -> Option<FinalMessage> {
    let fence = "```switchyard-report";
    let rest = match text.rfind(fence) {
        Some(start) => {
            let after = &text[start + fence.len()..];
            let end = after
                .find('\n')
                .and_then(|nl| after[nl + 1..].find("```").map(|e| start + fence.len() + nl + 1 + e + 3));
            match end {
                Some(end) => format!("{}\n{}", &text[..start], &text[end..]),
                None => text[..start].to_owned(),
            }
        }
        None => text.to_owned(),
    };
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let cut_here = rest.chars().count() > max;
    let kept: String = rest.chars().take(max).collect();
    Some(FinalMessage { text: kept, cut: cut_here || journal_cut })
}

/// What a report lacks for a supervisor to judge it, by its kind: nothing but
/// a summary, or findings without evidence. Question, blocker and triage
/// reports are short by nature and have no gaps.
pub fn report_gaps(r: &Report) -> Vec<String> {
    use crate::report::ReportKind;
    if matches!(r.kind, ReportKind::Question | ReportKind::Blocker | ReportKind::Triage) {
        return Vec::new();
    }
    let only_summary = r.findings.is_empty()
        && r.tests_run.is_empty()
        && r.open_questions.is_empty()
        && r.blockers.is_empty()
        && r.details.as_deref().is_none_or(|d| d.trim().is_empty())
        && r.acceptance.is_empty()
        && r.changed_files.is_empty()
        && r.proposed_subtasks.is_empty()
        && r.tests.is_empty();
    if only_summary {
        return vec!["the report block has only a summary".to_owned()];
    }
    let without =
        r.findings.iter().filter(|f| f.evidence.as_deref().is_none_or(|e| e.trim().is_empty())).count();
    if without > 0 {
        return vec![format!("{without} of {} findings have no evidence", r.findings.len())];
    }
    Vec::new()
}

/// Everything a supervisor needs to evaluate one member's work on a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportDigest {
    pub task: String,
    pub owner: String,
    pub state: ReportState,
    /// Switchyard's copy of the member's last report: claims.
    pub report: Option<Report>,
    /// The commands Switchyard saw in that report's turns (newest last).
    pub commands: Vec<CommandFact>,
    /// Ledger fields the member's provider never reports (e.g. `exit_code`).
    pub not_exposed: Vec<String>,
    /// Files that differ in the workspace (Git), verified by Switchyard.
    pub changed_files: Vec<String>,
    /// The member's final message outside its report block (claims).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_message: Option<FinalMessage>,
}

/// The digests Core built for one supervision turn, by task key.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reports {
    pub digests: std::collections::BTreeMap<String, ReportDigest>,
    /// Whether Core wrote each digest's [`report_file`] for this turn.
    pub files: bool,
    /// The "Team status" section (ADR 0054, [`super::status::render`]), when
    /// Core assessed the team for this turn.
    pub team: Option<String>,
    /// The mission's usage from the journal, read for this turn (ADR 0057): the
    /// budget section's figures. `None`: the summary uses the team's stored total.
    pub usage: Option<crate::usage::Breakdown>,
    /// The checkpoint's unfinished turns ([`super::CheckpointItem::Unfinished`]),
    /// as Core rebuilt them from its journal ([`super::recovery::render`]).
    /// `None`: Core could not read them; the prompt says the turn ended.
    pub recovery: Option<String>,
    /// Whether Core wrote [`super::CONTEXT_FILE`] for this turn: long context
    /// entries are then index lines (ADR 0063).
    pub context_file: bool,
    /// Entries Core wrote to [`super::KNOWLEDGE_FILE`] for this turn (what
    /// earlier teams in the project decided and found); 0: no file.
    pub knowledge: usize,
    /// The project requires an independent review before delivery (M7
    /// settings): the prompt says so before the lead plans, so its first "done"
    /// is not refused by the review gate (2026-12-08 benchmark).
    pub review_required: bool,
}

/// Bytes of a supervision prompt given to newly reported work, shared by the
/// reports of one checkpoint (each gets at least [`MIN_BRIEF`]).
pub const REPORTS_BUDGET: usize = 24 * 1024;
pub const MIN_BRIEF: usize = 3 * 1024;

/// The digest file of `task` in the workspace (inside the briefing folder,
/// which Git ignores).
pub fn report_file(task: &str) -> String {
    format!("{}/{}", super::BRIEFING_DIR, report_file_name(task))
}

/// The name of [`report_file`] inside the briefing folder.
pub fn report_file_name(task: &str) -> String {
    format!("report-{task}.md")
}

/// What Switchyard's ledger says about a test the member claims it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestCheck {
    /// The ledger has the command and its result agrees with the claim.
    Confirmed(String),
    /// The ledger has the command and its result contradicts the claim.
    Contradicted(String),
    /// The ledger has the command but not its result (the provider does not
    /// report exit codes, or it did not finish).
    Unconfirmed(String),
    /// The ledger has no such command in the report's turns.
    NotSeen,
}

impl TestCheck {
    pub fn describe(&self) -> String {
        match self {
            Self::Confirmed(s) => format!("confirmed by Switchyard ({s})"),
            Self::Contradicted(s) => format!("CONTRADICTED by Switchyard ({s})"),
            Self::Unconfirmed(s) => format!("not confirmed: {s}"),
            Self::NotSeen => "Switchyard saw no such command in this work".to_owned(),
        }
    }
}

/// A shell wrapper (`/bin/zsh -lc '…'`, `bash -c "…"`) around a script, unwrapped.
fn unwrap_shell(c: &str) -> &str {
    let c = c.trim();
    for shell in ["/bin/zsh", "/bin/bash", "/bin/sh", "zsh", "bash", "sh"] {
        for flag in [" -lc ", " -c "] {
            let prefix = format!("{shell}{flag}");
            if let Some(rest) = c.strip_prefix(prefix.as_str()) {
                let rest = rest.trim();
                for q in ['\'', '"'] {
                    if let Some(inner) = rest.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
                        return inner.trim();
                    }
                }
                return rest;
            }
        }
    }
    c
}

fn normalized(c: &str) -> String {
    unwrap_shell(c).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether a ledger command ran the claimed one: the same command line, or a
/// chain that ends with it (`cd x && cargo test`).
fn same_command(ledger: &str, claimed: &str) -> bool {
    let (l, c) = (normalized(ledger), normalized(claimed));
    !c.is_empty() && (l == c || [" && ", "; "].iter().any(|sep| l.ends_with(&format!("{sep}{c}"))))
}

/// Checks a claimed test run against the newest matching ledger command.
pub fn check_test(claim: ClaimedOutcome, command: &str, ledger: &[CommandFact]) -> TestCheck {
    let Some(c) = ledger.iter().rev().find(|c| same_command(&c.command, command)) else {
        return TestCheck::NotSeen;
    };
    let ran_ok = match (c.exit_code, c.status.as_str()) {
        (Some(code), _) => Some(code == 0),
        (None, "succeeded") => None,
        (None, "failed") => Some(false),
        _ => None,
    };
    let fact = match c.exit_code {
        Some(code) => format!("exit code {code}"),
        None => format!("{}, exit code not reported", c.status),
    };
    match (claim, ran_ok) {
        (ClaimedOutcome::Skipped, _) => {
            TestCheck::Unconfirmed(format!("claimed skipped, but it ran: {fact}"))
        }
        (ClaimedOutcome::Passed, Some(true))
        | (ClaimedOutcome::Failed | ClaimedOutcome::Error, Some(false)) => TestCheck::Confirmed(fact),
        (_, Some(_)) => TestCheck::Contradicted(fact),
        (_, None) => TestCheck::Unconfirmed(fact),
    }
}

fn fenced(s: &str) -> String {
    format!("`{}`", s.replace('`', "'"))
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let kept: String = s.chars().take(max).collect();
    format!("{kept}… [cut]")
}

/// How the final message is labelled: never as a finding, always as the
/// member's own unverified words.
fn final_message_label(d: &ReportDigest) -> &'static str {
    match (&d.report, d.state) {
        (None, ReportState::Unusable) => {
            "UNSTRUCTURED MEMBER CLAIM: the member's final message (its report block could not be used, so \
             nothing below is structured or verified by Switchyard; check it before relying on it)"
        }
        (None, _) => {
            "UNSTRUCTURED MEMBER CLAIM: the member's final message (it sent no structured report, so nothing \
             below is structured or verified by Switchyard; check it before relying on it)"
        }
        (Some(_), _) => {
            "SUPPLEMENTARY UNSTRUCTURED MEMBER CLAIM: the rest of the member's final message, outside its report \
             block (not structured, not verified by Switchyard; check it before relying on it)"
        }
    }
}

fn quoted(text: &str) -> String {
    text.lines().map(|l| format!("> {l}")).collect::<Vec<_>>().join("\n")
}

/// Whether the prompt shows the final message: when it is the only account of
/// the work, or when the report block lacks detail.
fn shows_final_message(d: &ReportDigest) -> bool {
    d.final_message.is_some()
        && (d.report.is_none() || d.report.as_ref().is_some_and(|r| !report_gaps(r).is_empty()))
}

fn final_message_block(d: &ReportDigest, max: usize) -> Option<String> {
    let m = d.final_message.as_ref()?;
    let over = m.text.chars().count() > max;
    let text: String = m.text.chars().take(max).collect();
    let mut s = format!("{}:\n{}", final_message_label(d), quoted(&text));
    if over || m.cut {
        s.push_str("\n> … [cut]");
    }
    Some(s)
}

/// The output of failed commands, newest first, within [`TAILS_BUDGET`].
fn failed_output_block(d: &ReportDigest) -> Option<String> {
    let mut s = String::from(
        "Output of failed commands (Switchyard's command record, redacted; the end of the output, newest first):",
    );
    let mut used = 0;
    let mut shown = 0;
    let mut left = 0;
    for c in d.commands.iter().rev().filter(|c| c.output_tail.is_some()) {
        let Some(t) = &c.output_tail else { continue };
        let len = t.text.chars().count();
        if shown >= MAX_TAILS || used + len > TAILS_BUDGET {
            left += 1;
            continue;
        }
        used += len;
        shown += 1;
        s.push_str(&format!(
            "\n- {} {}{} — {}{}:\n{}",
            fenced(&cut(&c.command, 300)),
            c.status,
            c.exit_code.map(|e| format!(", exit code {e}")).unwrap_or_default(),
            t.source,
            if t.cut { " (end only)" } else { "" },
            t.text.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")
        ));
    }
    if left > 0 {
        s.push_str(&format!("\n- output of {left} more failed commands not shown (size limit)"));
    }
    (shown > 0).then_some(s)
}

/// The parts of a digest in the order a supervisor needs them. Each is a
/// block of lines; the budgeted rendering keeps whole blocks (the final
/// message is cut to fit instead).
fn blocks(d: &ReportDigest, full: bool) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    let text = |s: &str| if full { s.to_owned() } else { cut(s, 1500) };
    let message_max = if full { FINAL_MESSAGE_MAX } else { FINAL_MESSAGE_BRIEF };
    let Some(r) = &d.report else {
        // Switchyard's record of what failed first: the message is cut to fit.
        if let Some(o) = failed_output_block(d) {
            out.push(("failed command output", o));
        }
        if let Some(m) = final_message_block(d, message_max) {
            out.push(("final message", m));
        }
        return out;
    };
    let mut head = format!("Summary ({} report, a claim): {}", r.kind.as_str(), r.summary);
    if let Some(res) = r.result {
        head.push_str(&format!("\nReview result: {}", res.as_str()));
    }
    let gaps = report_gaps(r);
    if !gaps.is_empty() {
        head.push_str(&format!(
            "\nINCOMPLETE structured report: {}.{}",
            gaps.join("; "),
            if d.final_message.is_some() {
                " The rest of the member's final message is below, as an unstructured claim."
            } else {
                " The member's final message has nothing else."
            }
        ));
    }
    out.push(("summary", head));
    if !r.blockers.is_empty() {
        let mut s = String::from("Blockers:");
        for b in &r.blockers {
            s.push_str(&format!("\n- {}", text(b)));
        }
        out.push(("blockers", s));
    }
    if let Some(q) = &r.question {
        out.push(("question", format!("Question: {q}")));
    }
    if !r.open_questions.is_empty() {
        let mut s = String::from("Open questions:");
        for q in &r.open_questions {
            s.push_str(&format!("\n- {}", text(q)));
        }
        out.push(("open questions", s));
    }
    if !r.tests_run.is_empty() {
        let mut s =
            String::from("Tests the member says it ran (checked against Switchyard's command record):");
        for t in &r.tests_run {
            let check = check_test(t.outcome, &t.command, &d.commands);
            s.push_str(&format!(
                "\n- {} claimed {}; {}{}",
                fenced(&t.command),
                t.outcome.as_str(),
                check.describe(),
                t.note.as_deref().map(|n| format!(" (note: {})", text(n))).unwrap_or_default()
            ));
        }
        out.push(("tests run", s));
    }
    if let Some(o) = failed_output_block(d) {
        out.push(("failed command output", o));
    }
    for (i, f) in r.findings.iter().enumerate() {
        let at = match (&f.path, f.line) {
            (Some(p), Some(l)) => format!(" at {p}:{l}"),
            (Some(p), None) => format!(" at {p}"),
            _ => String::new(),
        };
        let mut s =
            format!("Finding {} of {} [{}]{at}: {}", i + 1, r.findings.len(), f.severity.as_str(), f.title);
        match &f.evidence {
            Some(e) if !e.trim().is_empty() => s.push_str(&format!("\n  evidence: {}", text(e))),
            _ => s.push_str("\n  evidence: none given"),
        }
        if let Some(e) = &f.explanation {
            s.push_str(&format!("\n  explanation: {}", text(e)));
        }
        if let Some(e) = &f.suggestion {
            s.push_str(&format!("\n  suggestion: {}", text(e)));
        }
        out.push(("findings", s));
    }
    if !r.acceptance.is_empty() {
        let mut s = String::from("Acceptance criteria (the member's assessment):");
        for a in &r.acceptance {
            s.push_str(&format!(
                "\n- {}: {}{}",
                a.criterion,
                if a.met { "met" } else { "NOT met" },
                a.note.as_deref().map(|n| format!(" ({})", text(n))).unwrap_or_default()
            ));
        }
        out.push(("acceptance", s));
    }
    if !r.changed_files.is_empty() {
        out.push((
            "changed files",
            format!("Files the member says it changed: {}", r.changed_files.join(", ")),
        ));
    }
    if !r.proposed_subtasks.is_empty() {
        let mut s = String::from("Proposed subtasks:");
        for p in &r.proposed_subtasks {
            s.push_str(&format!(
                "\n- {}{}",
                p.title,
                p.description.as_deref().map(|d| format!(": {}", text(d))).unwrap_or_default()
            ));
        }
        out.push(("proposed subtasks", s));
    }
    if let Some(det) = &r.details {
        out.push(("details", format!("Details: {}", text(det))));
    }
    if (full || shows_final_message(d))
        && let Some(m) = final_message_block(d, message_max)
    {
        out.push(("final message", m));
    }
    out
}

/// Switchyard's own facts about the work (never claims).
fn verified(d: &ReportDigest, full: bool) -> String {
    let mut s = String::from("Verified by Switchyard:");
    if d.changed_files.is_empty() {
        s.push_str("\n- no file in the workspace differs (Git)");
    } else {
        s.push_str(&format!("\n- files that differ in the workspace (Git): {}", d.changed_files.join(", ")));
    }
    let failed: Vec<&CommandFact> =
        d.commands.iter().filter(|c| c.status == "failed" || c.exit_code.is_some_and(|e| e != 0)).collect();
    s.push_str(&format!(
        "\n- commands run in this work: {}, of which {} failed",
        d.commands.len(),
        failed.len()
    ));
    let listed: Vec<&CommandFact> =
        if full { d.commands.iter().collect() } else { failed.into_iter().take(5).collect() };
    for c in listed {
        let mut line = format!("\n  - {} {}", fenced(&cut(&c.command, 300)), c.status);
        if let Some(e) = c.exit_code {
            line.push_str(&format!(", exit code {e}"));
        }
        if let Some(ms) = c.duration_ms {
            line.push_str(&format!(", {ms} ms"));
        }
        s.push_str(&line);
    }
    if !d.not_exposed.is_empty() {
        s.push_str(&format!("\n- not reported by this provider: {}", d.not_exposed.join(", ")));
    }
    s
}

fn header(d: &ReportDigest) -> String {
    format!("Task {} ({}): {}", d.task, d.owner, d.state.as_str())
}

/// What the digest has instead of a report, when it has none.
fn no_report_line(d: &ReportDigest) -> &'static str {
    match d.state {
        ReportState::Unusable => "The member's report block could not be used: no structured report.",
        ReportState::NoReport => "The member finished without a structured report block.",
        _ => "No structured report from this member's last turn.",
    }
}

/// The whole digest, for [`report_file`].
pub fn render_full(d: &ReportDigest) -> String {
    let mut s = format!(
        "<!-- Written by Switchyard before every supervision turn: changes to this file are not kept. -->\n# {}\n\n",
        header(d)
    );
    if d.report.is_none() {
        s.push_str(no_report_line(d));
        s.push_str("\n\n");
    }
    for (_, b) in blocks(d, true) {
        s.push_str(&b);
        s.push_str("\n\n");
    }
    s.push_str(&verified(d, true));
    s.push('\n');
    s
}

/// The digest for a supervisor's prompt in at most about `budget` bytes. Whole
/// blocks are kept in order of importance; the final message is cut to the
/// room left. What does not fit is named, with the file that has it, so
/// nothing is dropped silently.
pub fn render_brief(d: &ReportDigest, budget: usize, file: Option<&str>) -> String {
    let mut s = String::new();
    if d.report.is_none() {
        s.push_str(&format!("\n  {}", no_report_line(d)));
    }
    let verified = verified(d, false);
    let mut used = verified.len() + s.len();
    let mut omitted: Vec<(&'static str, usize)> = Vec::new();
    let mut cut_message = false;
    for (name, mut b) in blocks(d, false) {
        if used + b.len() + 3 > budget && name == "final message" {
            // Cut the message to the room left rather than drop it.
            let room = budget.saturating_sub(used + 400);
            if room >= 500
                && let Some(m) = final_message_block(d, room / 2)
            {
                b = m;
                cut_message = true;
            }
        }
        if used + b.len() + 3 > budget && name != "summary" {
            match omitted.iter_mut().find(|(n, _)| *n == name) {
                Some((_, count)) => *count += 1,
                None => omitted.push((name, 1)),
            }
            continue;
        }
        used += b.len() + 3;
        s.push_str(&format!("\n  {}", b.replace('\n', "\n  ")));
    }
    s.push_str(&format!("\n  {}", verified.replace('\n', "\n  ")));
    if cut_message {
        omitted.push(("the rest of the final message", 1));
    }
    if !omitted.is_empty() {
        let names: Vec<String> =
            omitted.iter().map(|(n, c)| if *c > 1 { format!("{c} {n}") } else { (*n).to_owned() }).collect();
        s.push_str(&format!(
            "\n  Not shown here (prompt budget): {}. {}",
            names.join(", "),
            match file {
                Some(f) => format!("The full report is in `{f}`."),
                None => "Read the member's work in the workspace.".to_owned(),
            }
        ));
    } else if let Some(f) = file {
        s.push_str(&format!("\n  Full report: `{f}`."));
    }
    s
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::model::Role;
    use crate::report::parse_report;

    fn investigation() -> Report {
        let json = serde_json::json!({
            "type": "findings",
            "summary": "Three problems in the parser.",
            "findings": [
                { "severity": "high", "title": "Panics on empty input", "path": "src/parse.rs", "line": 40,
                  "evidence": "src/parse.rs:40 calls unwrap on the first token", "suggestion": "Return an error" },
                { "severity": "medium", "title": "Quadratic scan", "path": "src/scan.rs",
                  "evidence": "nested loop over the input at src/scan.rs:12-30" },
                { "severity": "low", "title": "Misleading comment", "path": "src/lib.rs", "line": 3,
                  "evidence": "says UTF-16, the code reads UTF-8" }
            ],
            "tests_run": [
                { "command": "cargo test -p parse", "outcome": "passed" },
                { "command": "cargo test -p scan", "outcome": "passed" },
                { "command": "cargo bench", "outcome": "skipped", "note": "too slow here" }
            ],
            "open_questions": ["Should empty input be an error or an empty document?"],
            "blockers": ["No access to the production corpus"]
        });
        parse_report(&format!("```switchyard-report\n{json}\n```"), Role::Investigate).unwrap()
    }

    fn fact(command: &str, status: &str, exit_code: Option<i64>) -> CommandFact {
        CommandFact {
            command: command.into(),
            status: status.into(),
            exit_code,
            duration_ms: Some(10),
            output_tail: None,
        }
    }

    fn digest() -> ReportDigest {
        ReportDigest {
            task: "audit".into(),
            owner: "analyst".into(),
            state: ReportState::Reported,
            report: Some(investigation()),
            commands: vec![
                fact("/bin/zsh -lc 'cargo test -p parse'", "succeeded", Some(0)),
                fact("cd crates && cargo test -p scan", "failed", Some(101)),
            ],
            not_exposed: vec!["stderr".into()],
            changed_files: vec![],
            final_message: None,
        }
    }

    #[test]
    fn the_full_report_has_every_finding_with_its_evidence_and_the_checked_tests() {
        let full = render_full(&digest());
        for needle in [
            "Task audit (analyst): reported",
            "Finding 1 of 3 [high] at src/parse.rs:40: Panics on empty input",
            "evidence: src/parse.rs:40 calls unwrap on the first token",
            "Finding 3 of 3 [low] at src/lib.rs:3",
            "`cargo test -p parse` claimed passed; confirmed by Switchyard (exit code 0)",
            "`cargo test -p scan` claimed passed; CONTRADICTED by Switchyard (exit code 101)",
            "`cargo bench` claimed skipped; Switchyard saw no such command",
            "Open questions:\n- Should empty input be an error",
            "Blockers:\n- No access to the production corpus",
            "no file in the workspace differs (Git)",
            "commands run in this work: 2, of which 1 failed",
            "not reported by this provider: stderr",
        ] {
            assert!(full.contains(needle), "missing {needle:?} in:\n{full}");
        }
    }

    #[test]
    fn a_brief_over_its_budget_names_what_it_left_out_and_where_it_is() {
        let d = digest();
        let roomy = render_brief(&d, 10_000, Some(".switchyard/report-audit.md"));
        assert!(roomy.contains("Finding 3 of 3"), "{roomy}");
        assert!(roomy.contains("Full report: `.switchyard/report-audit.md`"));
        assert!(!roomy.contains("Not shown here"));
        let tight = render_brief(&d, 900, Some(".switchyard/report-audit.md"));
        assert!(tight.contains("Summary (findings report, a claim): Three problems"), "{tight}");
        assert!(tight.contains("Blockers:"), "blockers come before findings: {tight}");
        assert!(tight.contains("CONTRADICTED"), "test checks come before findings: {tight}");
        assert!(
            tight.contains("Not shown here (prompt budget): ") && tight.contains("findings"),
            "the omission is named: {tight}"
        );
        assert!(tight.contains("The full report is in `.switchyard/report-audit.md`."));
        assert!(tight.contains("commands run in this work: 2, of which 1 failed"), "facts are always shown");
    }

    #[test]
    fn claimed_tests_are_checked_against_the_ledger() {
        let ledger = vec![
            fact("bash -c \"npm test\"", "succeeded", Some(0)),
            fact("make check", "succeeded", None),
            fact("make lint", "failed", None),
            fact("cargo test", "failed", Some(1)),
            fact("cargo test", "succeeded", Some(0)),
        ];
        use ClaimedOutcome::*;
        assert_eq!(check_test(Passed, "npm  test", &ledger), TestCheck::Confirmed("exit code 0".into()));
        assert!(matches!(check_test(Passed, "make check", &ledger), TestCheck::Unconfirmed(_)));
        assert!(matches!(check_test(Passed, "make lint", &ledger), TestCheck::Contradicted(_)));
        // The newest run counts.
        assert!(matches!(check_test(Passed, "cargo test", &ledger), TestCheck::Confirmed(_)));
        assert!(matches!(check_test(Failed, "cargo test", &ledger), TestCheck::Contradicted(_)));
        assert_eq!(check_test(Passed, "pytest", &ledger), TestCheck::NotSeen);
        // A different command that merely contains the claimed one is not it.
        assert_eq!(check_test(Passed, "test", &ledger), TestCheck::NotSeen);
    }

    #[test]
    fn every_way_a_turn_ends_has_its_own_state() {
        let ends = [
            WorkerOutcome::Delivered { summary: "s".into() },
            WorkerOutcome::Question { summary: "q".into() },
            WorkerOutcome::Blocker { summary: "b".into() },
            WorkerOutcome::Failed { reason: format!("{UNUSABLE_PREFIX}: invalid JSON") },
            WorkerOutcome::Failed { reason: "the session ended".into() },
            WorkerOutcome::TurnFailed { reason: "the turn failed".into(), setback: None },
            WorkerOutcome::Interrupted { reason: "outside scope".into() },
        ]
        .map(|o| TurnEnd::of(&o, false));
        let mut all: Vec<TurnEnd> = ends.to_vec();
        all.push(TurnEnd::of(&WorkerOutcome::Delivered { summary: "s".into() }, true));
        all.push(TurnEnd::of(&WorkerOutcome::Failed { reason: format!("{NO_REPORT_PREFIX}: none") }, false));
        assert_eq!(all[7], TurnEnd::Incomplete);
        assert_eq!(all[8], TurnEnd::NoReport);
        assert_eq!(all[3], TurnEnd::Unusable);
        let unique: std::collections::BTreeSet<String> = all.iter().map(|e| format!("{e:?}")).collect();
        assert_eq!(unique.len(), all.len() - 1, "{all:?}");
        // Each state has its own wire name and prompt label; a turn without a block is
        // never called an unusable report.
        let states = [
            ReportState::NotStarted,
            ReportState::Working,
            ReportState::Reported,
            ReportState::Incomplete,
            ReportState::Waiting,
            ReportState::Blocked,
            ReportState::Unusable,
            ReportState::NoReport,
            ReportState::FailedBeforeReport,
            ReportState::Interrupted,
            ReportState::Cancelled,
        ];
        let codes: std::collections::BTreeSet<&str> = states.iter().map(|s| s.code()).collect();
        let labels: std::collections::BTreeSet<&str> = states.iter().map(|s| s.as_str()).collect();
        assert_eq!((codes.len(), labels.len()), (states.len(), states.len()));
        assert_eq!(ReportState::NoReport.as_str(), "finished without a structured report");
        assert_eq!(ReportState::Incomplete.code(), "incomplete");
        assert!(!ReportState::NoReport.as_str().contains("unusable"));
    }

    #[test]
    fn a_digest_without_a_report_still_shows_the_facts() {
        let d = ReportDigest { report: None, state: ReportState::FailedBeforeReport, ..digest() };
        let full = render_full(&d);
        assert!(
            full.contains("failed before reporting")
                && full.contains("No structured report from this member's last turn")
        );
        let brief = render_brief(&d, 2000, None);
        assert!(brief.contains("commands run in this work: 2"), "{brief}");
    }

    fn tail(text: &str) -> Option<OutputTail> {
        output_tail("stderr", text, false, OUTPUT_TAIL)
    }

    const PROSE: &str = "I read the parser.\n\n1. parse.rs:40 unwraps the first token, so empty input panics.\n\
        2. scan.rs is quadratic.\n\nTests: cargo test -p scan failed (ordering).";

    #[test]
    fn a_complete_report_keeps_its_final_message_in_the_file_only() {
        let d = ReportDigest {
            final_message: final_message(
                &format!("{PROSE}\n\n```switchyard-report\n{{\"type\": \"findings\"}}\n```\n"),
                false,
                FINAL_MESSAGE_MAX,
            ),
            ..digest()
        };
        let m = d.final_message.as_ref().unwrap();
        assert!(!m.text.contains("switchyard-report"), "the block is not repeated: {}", m.text);
        assert!(report_gaps(d.report.as_ref().unwrap()).is_empty());
        let brief = render_brief(&d, REPORTS_BUDGET, Some("f.md"));
        assert!(!brief.contains("UNSTRUCTURED"), "a complete report needs no fallback: {brief}");
        let full = render_full(&d);
        assert!(
            full.contains("SUPPLEMENTARY UNSTRUCTURED MEMBER CLAIM")
                && full.contains("> 2. scan.rs is quadratic")
        );
    }

    #[test]
    fn a_missing_report_shows_the_final_message_as_an_unstructured_claim() {
        let d = ReportDigest {
            report: None,
            state: ReportState::NoReport,
            final_message: final_message(PROSE, false, FINAL_MESSAGE_MAX),
            ..digest()
        };
        for text in [render_brief(&d, REPORTS_BUDGET, Some("f.md")), render_full(&d)] {
            assert!(text.contains("finished without a structured report"), "{text}");
            assert!(!text.contains("unusable"), "{text}");
            assert!(text.contains(
                "UNSTRUCTURED MEMBER CLAIM: the member's final message (it sent no structured report"
            ));
            assert!(text.contains("> 1. parse.rs:40 unwraps the first token"), "{text}");
            assert!(!text.contains("Finding 1 of"), "prose is never shown as a finding: {text}");
        }
        let unusable = ReportDigest { state: ReportState::Unusable, ..d.clone() };
        let brief = render_brief(&unusable, REPORTS_BUDGET, None);
        assert!(
            brief.contains("report block could not be used: no structured report")
                && !brief.contains("sent no structured")
        );
        assert!(render_full(&unusable).contains("unusable report block"));
        // Over its budget, the message is cut to fit and the cut is named.
        let long = ReportDigest {
            final_message: final_message(&"word ".repeat(3000), false, FINAL_MESSAGE_MAX),
            ..d.clone()
        };
        let tight = render_brief(&long, MIN_BRIEF, Some("f.md"));
        assert!(tight.contains("UNSTRUCTURED MEMBER CLAIM") && tight.contains("… [cut]"), "{tight}");
        assert!(tight.len() <= MIN_BRIEF + 200, "{}", tight.len());
        assert!(tight.contains("Not shown here (prompt budget): the rest of the final message"), "{tight}");
    }

    #[test]
    fn a_partial_report_is_incomplete_and_brings_the_rest_of_the_final_message() {
        let only_summary = parse_report(
            "```switchyard-report\n{\"type\": \"findings\", \"summary\": \"Three problems.\"}\n```",
            Role::Investigate,
        )
        .unwrap();
        assert_eq!(report_gaps(&only_summary), vec!["the report block has only a summary".to_owned()]);
        let mut no_evidence = investigation();
        no_evidence.findings[1].evidence = None;
        assert_eq!(report_gaps(&no_evidence), vec!["1 of 3 findings have no evidence".to_owned()]);
        let d = ReportDigest {
            state: ReportState::Incomplete,
            report: Some(only_summary),
            final_message: final_message(
                &format!(
                    "{PROSE}\n```switchyard-report\n{{\"type\": \"findings\", \"summary\": \"Three problems.\"}}\n```"
                ),
                false,
                FINAL_MESSAGE_MAX,
            ),
            ..digest()
        };
        let brief = render_brief(&d, REPORTS_BUDGET, Some("f.md"));
        for needle in [
            "Summary (findings report, a claim): Three problems.",
            "INCOMPLETE structured report: the report block has only a summary.",
            "SUPPLEMENTARY UNSTRUCTURED MEMBER CLAIM",
            "> 2. scan.rs is quadratic.",
        ] {
            assert!(brief.contains(needle), "missing {needle:?}:\n{brief}");
        }
        assert!(!brief.contains("Finding 1 of"), "{brief}");
        assert!(render_full(&d).contains("Task audit (analyst): incomplete structured report"));
        assert!(!brief.contains("\"type\": \"findings\""), "the block is not repeated as prose: {brief}");
    }

    #[test]
    fn failed_commands_bring_the_end_of_their_output_within_limits() {
        let long = format!("{}\nFAILED: test_order (expected [a, b])", "noise line\n".repeat(400));
        let t = tail(&long).unwrap();
        assert!(t.cut && t.text.chars().count() <= OUTPUT_TAIL && t.text.ends_with("expected [a, b])"));
        assert!(!t.text.starts_with("ise"), "starts at a line: {:?}", &t.text[..20]);
        assert_eq!(tail("  \n"), None);
        let mut commands = vec![CommandFact { output_tail: None, ..fact("ls", "succeeded", Some(0)) }];
        for i in 0..8 {
            commands.push(CommandFact {
                output_tail: tail(&format!("{}\nerror {i}", "x".repeat(1000))),
                ..fact(&format!("check {i}"), "failed", Some(3))
            });
        }
        let d = ReportDigest { commands, ..digest() };
        let brief = render_brief(&d, REPORTS_BUDGET, None);
        assert!(brief.contains("Output of failed commands"), "{brief}");
        assert!(brief.contains("`check 7` failed, exit code 3 — stderr") && brief.contains("error 7"));
        assert!(!brief.contains("error 0"), "the total is bounded: {brief}");
        assert!(brief.contains("more failed commands not shown (size limit)"));
        let shown = brief.matches("    error ").count();
        assert!(shown <= MAX_TAILS && shown * 1000 <= TAILS_BUDGET, "{shown}");
        assert!(!brief.contains("`ls` succeeded —"), "no output of successful commands");
    }
}
