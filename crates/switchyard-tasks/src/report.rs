//! The `switchyard-report` block an agent ends a turn with (ADR 0025).
//!
//! The task context tells the agent to finish its final message with exactly
//! one fenced block:
//!
//! ````text
//! ```switchyard-report
//! { "type": "findings", "summary": "…", … }
//! ```
//! ````
//!
//! Core parses and validates it. A report is what the agent *says*: findings,
//! a proposal, a review verdict, a question. It never authorizes anything.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::model::{ReviewResult, Role, Severity, TaskKind};

/// Largest report accepted (the fenced block's JSON).
pub const MAX_REPORT_BYTES: usize = 48 * 1024;
const MAX_SUMMARY: usize = 2000;
const MAX_TEXT: usize = 4000;
const MAX_FINDINGS: usize = 50;
const MAX_SUBTASKS: usize = 10;
const FENCE: &str = "```switchyard-report";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportKind {
    /// Investigation results.
    Findings,
    /// A plan, optionally with proposed subtasks.
    Proposal,
    /// Implementation done.
    Implementation,
    /// A review verdict.
    Review,
    /// The agent cannot continue.
    Blocker,
    /// The agent needs an answer from the operator.
    Question,
    /// Reasoning's decision on a review's findings (workflow, ADR 0038):
    /// `decision` is `fix` (send them to implementation) or `dispute` (send
    /// the reasoning back to the reviewer).
    Triage,
}

impl ReportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Findings => "findings",
            Self::Proposal => "proposal",
            Self::Implementation => "implementation",
            Self::Review => "review",
            Self::Blocker => "blocker",
            Self::Question => "question",
            Self::Triage => "triage",
        }
    }
}

/// Which kind of test a command runs (ADR 0039). Unit, integration and
/// regression tests are always required; browser tests when the change
/// touches the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestKind {
    Unit,
    Integration,
    Regression,
    Browser,
}

impl TestKind {
    pub const REQUIRED: [TestKind; 3] = [TestKind::Unit, TestKind::Integration, TestKind::Regression];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unit => "unit",
            Self::Integration => "integration",
            Self::Regression => "regression",
            Self::Browser => "browser",
        }
    }
}

/// A test command the implementer names (ADR 0039). Core runs it, without a
/// shell, after the policy allows it; the agent never runs it on its behalf.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCommand {
    pub kind: TestKind,
    /// The program and its arguments.
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Seconds; Core caps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u32>,
}

/// Most test commands one implementation report may name.
pub const MAX_TESTS: usize = 20;

/// What reasoning decided about a review's findings (ADR 0038).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageDecision {
    /// The findings should be addressed: implementation fixes them.
    Fix,
    /// The findings should not be addressed as reported: the reviewer gets
    /// the reasoning and reviews again.
    Dispute,
}

impl TriageDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fix => "fix",
            Self::Dispute => "dispute",
        }
    }
}

impl ReportKind {
    /// Report types each role may send.
    pub fn allowed_for(self, role: Role) -> bool {
        use ReportKind::*;
        match role {
            Role::Investigate => matches!(self, Findings | Proposal | Triage | Blocker | Question),
            Role::Implement => matches!(self, Implementation | Proposal | Blocker | Question),
            Role::Review => matches!(self, Review | Blocker | Question),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportFinding {
    /// Optional: a finding without one is [`Severity::Unspecified`], never a
    /// rating Switchyard made up (2026-12-08: a useful report was discarded,
    /// and its task run again, for a missing severity).
    #[serde(default = "unspecified")]
    pub severity: Severity,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    /// What the finding rests on: the code, output or document it was read
    /// from (context v7). A claim, like the rest of the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

fn unspecified() -> Severity {
    Severity::Unspecified
}

/// Each finding's shape, before the report is decoded, so that a usable
/// finding is not lost over a naming detail and a missing essential field is
/// named precisely:
/// - `"finding"` holding the statement (the key agents used for it in the
///   2026-12-08 benchmark, twice) is read as `"title"` when there is no title;
/// - a finding without a statement is refused, naming the finding and the field;
/// - a severity that is not one of the known values is refused, naming them.
fn check_findings(obj: &mut serde_json::Map<String, Value>) -> Result<(), ReportError> {
    let Some(Value::Array(findings)) = obj.get_mut("findings") else { return Ok(()) };
    for (i, f) in findings.iter_mut().enumerate() {
        let n = i + 1;
        let Some(f) = f.as_object_mut() else {
            return Err(ReportError::Invalid(format!("finding {n} is not a JSON object")));
        };
        if !f.contains_key("title")
            && let Some(Value::String(statement)) = f.remove("finding")
        {
            f.insert("title".into(), Value::String(statement));
        }
        if !f.get("title").is_some_and(Value::is_string) {
            return Err(ReportError::Invalid(format!(
                "finding {n} has no \"title\": its one-line statement is required (the other fields are optional)"
            )));
        }
        match f.get("severity") {
            None | Some(Value::Null) => {
                f.remove("severity");
            }
            Some(Value::String(s)) if s.parse::<Severity>().is_ok() => {}
            Some(other) => {
                let known: Vec<&str> = Severity::ALL.iter().map(|s| s.as_str()).collect();
                return Err(ReportError::Invalid(format!(
                    "finding {n}: severity {other} is not one of {}; leave it out if you cannot rate it",
                    known.join(", ")
                )));
            }
        }
    }
    Ok(())
}

/// How a test the agent ran ended, by its own account (context v7). Core
/// checks it against its command ledger (ADR 0052); the claim never counts
/// as a result by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimedOutcome {
    Passed,
    Failed,
    Error,
    Skipped,
}

impl ClaimedOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Error => "error",
            Self::Skipped => "skipped",
        }
    }
}

/// A test (or check) the agent says it ran in this turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestRun {
    /// The command line as the agent ran it.
    pub command: String,
    pub outcome: ClaimedOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A dependency of a proposed subtask: an earlier subtask of the same report
/// (by index) or an existing task (by id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SubtaskDependency {
    Index(usize),
    Task(Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedSubtask {
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_kind")]
    pub kind: TaskKind,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<SubtaskDependency>,
}

fn default_kind() -> TaskKind {
    TaskKind::General
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceCheck {
    pub criterion: String,
    pub met: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A validated report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    #[serde(rename = "type")]
    pub kind: ReportKind,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<ReportFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposed_subtasks: Vec<ProposedSubtask>,
    /// Review verdict (only for `review`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ReviewResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance: Vec<AcceptanceCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// The test commands to run before review (only for `implementation`, ADR 0039).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<TestCommand>,
    /// Reasoning's decision (only for `triage`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<TriageDecision>,
    /// Tests or checks the agent ran and what it says they did (context v7).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests_run: Vec<TestRun>,
    /// Questions the work leaves open (context v7).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_questions: Vec<String>,
    /// What stops or limits the work (context v7).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<String>,
    /// Top-level fields the schema does not know (kept for the operator).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unexpected_fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReportError {
    #[error("the turn ended without a switchyard-report block")]
    Missing,
    #[error("the switchyard-report block is not closed")]
    Unterminated,
    #[error("the report is larger than {MAX_REPORT_BYTES} bytes")]
    TooLarge,
    #[error("the report is not valid: {0}")]
    Invalid(String),
    #[error("a {role} assignment cannot send a {kind:?} report")]
    WrongKind { role: Role, kind: ReportKind },
}

const KNOWN: &[&str] = &[
    "type",
    "summary",
    "details",
    "findings",
    "proposed_subtasks",
    "result",
    "acceptance",
    "changed_files",
    "question",
    "decision",
    "tests",
    "tests_run",
    "open_questions",
    "blockers",
];

/// Most entries in `tests_run`, `open_questions` or `blockers`.
pub const MAX_LIST: usize = 20;

/// Finds the last `switchyard-report` block in `text` and validates it for
/// an assignment with `role`.
pub fn parse_report(text: &str, role: Role) -> Result<Report, ReportError> {
    let start = text.rfind(FENCE).ok_or(ReportError::Missing)?;
    let after = &text[start + FENCE.len()..];
    let body_start = after.find('\n').ok_or(ReportError::Unterminated)? + 1;
    let body = &after[body_start..];
    let end = body.find("```").ok_or(ReportError::Unterminated)?;
    let json = body[..end].trim();
    if json.len() > MAX_REPORT_BYTES {
        return Err(ReportError::TooLarge);
    }
    let value: Value = serde_json::from_str(json).map_err(|e| ReportError::Invalid(e.to_string()))?;
    let obj = value.as_object().ok_or_else(|| ReportError::Invalid("not a JSON object".into()))?;
    let mut unexpected: Vec<String> = obj.keys().filter(|k| !KNOWN.contains(&k.as_str())).cloned().collect();
    unexpected.sort();
    let mut known = obj.clone();
    known.retain(|k, _| KNOWN.contains(&k.as_str()));
    check_findings(&mut known)?;
    let mut report: Report =
        serde_json::from_value(Value::Object(known)).map_err(|e| ReportError::Invalid(e.to_string()))?;
    report.unexpected_fields = unexpected;
    drop_misplaced(&mut report);
    validate(&report, role)?;
    Ok(report)
}

/// A field this kind of report does not carry is dropped, never a reason to
/// reject the whole report: the rest of the turn's work stays usable (a
/// findings report that also proposed subtasks was rejected three times in
/// real use, 2026-12-02). The drop is named in `unexpected_fields` for the
/// operator. Nothing here can grant anything: a report is a claim.
fn drop_misplaced(r: &mut Report) {
    let mut ignored = Vec::new();
    let mut note = |field: &str, why: &str| ignored.push(format!("{field} (ignored: {why})"));
    let kind = r.kind;
    if kind != ReportKind::Proposal && !r.proposed_subtasks.is_empty() {
        r.proposed_subtasks.clear();
        note("proposed_subtasks", "only a proposal proposes subtasks");
    }
    if kind != ReportKind::Implementation && !r.tests.is_empty() {
        r.tests.clear();
        note("tests", "only an implementation report names test commands");
    }
    if kind != ReportKind::Review && r.result.is_some() {
        r.result = None;
        note("result", "only a review has a result");
    }
    if kind != ReportKind::Triage && r.decision.is_some() {
        r.decision = None;
        note("decision", "only a triage report has a decision");
    }
    if kind == ReportKind::Triage && !r.findings.is_empty() {
        r.findings.clear();
        note("findings", "a triage report has no findings of its own");
    }
    r.unexpected_fields.extend(ignored);
}

fn too_long(field: &str, s: &str, max: usize) -> Result<(), ReportError> {
    if s.chars().count() > max {
        return Err(ReportError::Invalid(format!("{field} is longer than {max} characters")));
    }
    Ok(())
}

fn validate(r: &Report, role: Role) -> Result<(), ReportError> {
    if !r.kind.allowed_for(role) {
        return Err(ReportError::WrongKind { role, kind: r.kind });
    }
    if r.summary.trim().is_empty() {
        return Err(ReportError::Invalid("summary is empty".into()));
    }
    too_long("summary", &r.summary, MAX_SUMMARY)?;
    if let Some(d) = &r.details {
        too_long("details", d, MAX_TEXT)?;
    }
    if r.findings.len() > MAX_FINDINGS {
        return Err(ReportError::Invalid(format!("more than {MAX_FINDINGS} findings")));
    }
    for f in &r.findings {
        if f.title.trim().is_empty() {
            return Err(ReportError::Invalid("a finding has no title".into()));
        }
        too_long("finding title", &f.title, 300)?;
        for t in [&f.explanation, &f.suggestion, &f.evidence].into_iter().flatten() {
            too_long("finding text", t, MAX_TEXT)?;
        }
    }
    if r.kind == ReportKind::Review && r.result.is_none() {
        return Err(ReportError::Invalid("a review needs a result".into()));
    }
    if r.kind == ReportKind::Triage && r.decision.is_none() {
        return Err(ReportError::Invalid("a triage report needs a decision: fix or dispute".into()));
    }
    if r.tests.len() > MAX_TESTS {
        return Err(ReportError::Invalid(format!("more than {MAX_TESTS} test commands")));
    }
    for (i, t) in r.tests.iter().enumerate() {
        if t.command.is_empty() || t.command.iter().any(|a| a.is_empty() || a.contains('\0')) {
            return Err(ReportError::Invalid(format!("test {i} has an empty command or argument")));
        }
        if t.command.len() > 64 || t.command.iter().any(|a| a.chars().count() > 1000) {
            return Err(ReportError::Invalid(format!("test {i}'s command is too long")));
        }
        if let Some(n) = &t.name {
            too_long("test name", n, 200)?;
        }
    }
    for (field, n) in [
        ("tests_run", r.tests_run.len()),
        ("open_questions", r.open_questions.len()),
        ("blockers", r.blockers.len()),
    ] {
        if n > MAX_LIST {
            return Err(ReportError::Invalid(format!("more than {MAX_LIST} entries in {field}")));
        }
    }
    for t in &r.tests_run {
        if t.command.trim().is_empty() {
            return Err(ReportError::Invalid("a tests_run entry has no command".into()));
        }
        too_long("tests_run command", &t.command, 1000)?;
        if let Some(n) = &t.note {
            too_long("tests_run note", n, MAX_TEXT)?;
        }
    }
    for q in r.open_questions.iter().chain(&r.blockers) {
        too_long("open question or blocker", q, MAX_TEXT)?;
    }
    if r.proposed_subtasks.len() > MAX_SUBTASKS {
        return Err(ReportError::Invalid(format!("more than {MAX_SUBTASKS} proposed subtasks")));
    }
    for (i, s) in r.proposed_subtasks.iter().enumerate() {
        if s.title.trim().is_empty() {
            return Err(ReportError::Invalid(format!("proposed subtask {i} has no title")));
        }
        too_long("subtask title", &s.title, 200)?;
        for d in &s.depends_on {
            if let SubtaskDependency::Index(j) = d
                && *j >= i
            {
                return Err(ReportError::Invalid(format!(
                    "proposed subtask {i} depends on subtask {j}, which is not an earlier one"
                )));
            }
        }
    }
    if r.kind == ReportKind::Question && r.question.as_deref().is_none_or(|q| q.trim().is_empty()) {
        return Err(ReportError::Invalid("a question report needs a question".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-08 benchmark: a useful report was discarded, and its task run
    /// again, because a finding had no severity (and named its statement
    /// "finding"). Severity is optional and stays unrated; the statement is the
    /// one essential field, and its absence is named precisely.
    #[test]
    fn a_finding_needs_its_statement_but_not_a_severity() {
        let report = |findings: &str| {
            format!(
                "```switchyard-report\n{{\"type\": \"findings\", \"summary\": \"s\", \"findings\": {findings}}}\n```"
            )
        };
        let parse = |f: &str| parse_report(&report(f), Role::Investigate);
        // With a severity: as before.
        let r = parse(r#"[{"severity": "high", "title": "Off by one", "path": "src/a.rs"}]"#).unwrap();
        assert_eq!((r.findings[0].severity, r.findings[0].title.as_str()), (Severity::High, "Off by one"));
        // Without one: kept, unrated, every other field intact.
        let r =
            parse(r#"[{"title": "Tries is 5", "evidence": "client.py:5", "path": "client.py", "line": 5}]"#)
                .unwrap();
        let f = &r.findings[0];
        assert_eq!(f.severity, Severity::Unspecified);
        assert_eq!(
            (f.evidence.as_deref(), f.path.as_deref(), f.line),
            (Some("client.py:5"), Some("client.py"), Some(5))
        );
        assert_eq!(serde_json::to_value(f).unwrap()["severity"], "unspecified");
        // Sent as "unspecified", or null: the same.
        for s in [r#""unspecified""#, "null"] {
            let r = parse(&format!(r#"[{{"severity": {s}, "title": "t"}}]"#)).unwrap();
            assert_eq!(r.findings[0].severity, Severity::Unspecified, "{s}");
        }
        // The benchmark's report: the statement under "finding", no severity.
        let r = parse(r#"[{"finding": "Default is 5 tries", "evidence": "client.py:5"}]"#).unwrap();
        assert_eq!(
            (r.findings[0].title.as_str(), r.findings[0].severity),
            ("Default is 5 tries", Severity::Unspecified)
        );
        // A title wins over "finding"; the other key is left alone (and ignored).
        let r = parse(r#"[{"title": "T", "finding": "F"}]"#).unwrap();
        assert_eq!(r.findings[0].title, "T");
        // A severity that is not one of the values: refused, naming them.
        let e = parse(r#"[{"title": "t"}, {"severity": "severe", "title": "u"}]"#).unwrap_err().to_string();
        assert!(
            e.contains(
                "finding 2: severity \"severe\" is not one of info, low, medium, high, critical, unspecified"
            ),
            "{e}"
        );
        let e = parse(r#"[{"severity": 3, "title": "t"}]"#).unwrap_err().to_string();
        assert!(e.contains("finding 1: severity 3 is not one of"), "{e}");
        // The statement is essential: refused, naming the finding and the field.
        let e = parse(r#"[{"title": "ok"}, {"severity": "low", "evidence": "x"}]"#).unwrap_err().to_string();
        assert!(e.contains("finding 2 has no \"title\""), "{e}");
        let e = parse(r#"[{"title": "   "}]"#).unwrap_err().to_string();
        assert!(e.contains("a finding has no title"), "an empty title is still refused: {e}");
        let e = parse(r#"["just text"]"#).unwrap_err().to_string();
        assert!(e.contains("finding 1 is not a JSON object"), "{e}");
        // The rest of the schema is as strict as before.
        let e = parse_report("```switchyard-report\n{\"type\": \"findings\"}\n```", Role::Investigate)
            .unwrap_err();
        assert!(e.to_string().contains("summary"), "{e}");
        // A stored finding from before (always rated) still loads; one without a rating loads unrated.
        let old: ReportFinding = serde_json::from_str(r#"{"severity": "low", "title": "t"}"#).unwrap();
        assert_eq!(old.severity, Severity::Low);
        let unrated: ReportFinding = serde_json::from_str(r#"{"title": "t"}"#).unwrap();
        assert_eq!(unrated.severity, Severity::Unspecified);
    }

    fn wrap(json: &str) -> String {
        format!("Here is my work.\n\n```switchyard-report\n{json}\n```\n")
    }

    #[test]
    fn a_review_report_is_parsed() {
        let r = parse_report(
            &wrap(r#"{"type":"review","summary":"One problem","result":"changes_requested",
                "findings":[{"severity":"high","title":"Off by one","path":"src/a.rs","line":3,"suggestion":"use <="}],
                "acceptance":[{"criterion":"tests pass","met":false}]}"#),
            Role::Review,
        )
        .unwrap();
        assert_eq!(r.result, Some(ReviewResult::ChangesRequested));
        assert_eq!(r.findings[0].severity, Severity::High);
        assert_eq!(r.findings[0].line, Some(3));
        assert!(!r.acceptance[0].met);
    }

    #[test]
    fn the_last_block_wins_and_unknown_fields_are_kept_aside() {
        let text = format!(
            "{}\nlater:\n{}",
            wrap(r#"{"type":"findings","summary":"old"}"#),
            wrap(r#"{"type":"findings","summary":"new","mood":"good"}"#)
        );
        let r = parse_report(&text, Role::Investigate).unwrap();
        assert_eq!(r.summary, "new");
        assert_eq!(r.unexpected_fields, vec!["mood"]);
    }

    #[test]
    fn proposals_carry_validated_subtasks() {
        let id = Uuid::now_v7();
        let r = parse_report(
            &wrap(&format!(
                r#"{{"type":"proposal","summary":"Plan","proposed_subtasks":[
                {{"title":"Implement parser","kind":"implementation","acceptance_criteria":["tests"]}},
                {{"title":"Review parser","depends_on":[0,"{id}"]}}]}}"#
            )),
            Role::Investigate,
        )
        .unwrap();
        assert_eq!(r.proposed_subtasks.len(), 2);
        assert_eq!(
            r.proposed_subtasks[1].depends_on,
            vec![SubtaskDependency::Index(0), SubtaskDependency::Task(id)]
        );
        let forward =
            wrap(r#"{"type":"proposal","summary":"x","proposed_subtasks":[{"title":"a","depends_on":[0]}]}"#);
        assert!(matches!(parse_report(&forward, Role::Investigate), Err(ReportError::Invalid(_))));
    }

    #[test]
    fn invalid_reports_are_refused() {
        assert_eq!(parse_report("no block here", Role::Review), Err(ReportError::Missing));
        assert_eq!(
            parse_report("```switchyard-report\n{\"type\":", Role::Review),
            Err(ReportError::Unterminated)
        );
        let cases = [
            (r#"{"type":"review","summary":"x"}"#, Role::Review),
            (r#"{"type":"findings","summary":"  "}"#, Role::Investigate),
            (r#"{"type":"teleport","summary":"x"}"#, Role::Investigate),
            (r#"{"type":"question","summary":"x"}"#, Role::Investigate),
            (r#"[1,2]"#, Role::Investigate),
        ];
        for (json, role) in cases {
            assert!(parse_report(&wrap(json), role).is_err(), "{json}");
        }
        let big = format!(r#"{{"type":"findings","summary":"{}"}}"#, "x".repeat(MAX_REPORT_BYTES));
        assert_eq!(parse_report(&wrap(&big), Role::Investigate), Err(ReportError::TooLarge));
    }

    #[test]
    fn a_role_can_only_send_its_kinds_of_report() {
        let impl_report = wrap(r#"{"type":"implementation","summary":"done"}"#);
        assert!(parse_report(&impl_report, Role::Implement).is_ok());
        assert!(matches!(parse_report(&impl_report, Role::Review), Err(ReportError::WrongKind { .. })));
        let review = wrap(r#"{"type":"review","summary":"ok","result":"approved"}"#);
        assert!(matches!(parse_report(&review, Role::Implement), Err(ReportError::WrongKind { .. })));
    }

    #[test]
    fn reasoning_reports_a_triage_decision() {
        let r = parse_report(
            &wrap(r#"{"type":"triage","decision":"dispute","summary":"Checked upstream","details":"why"}"#),
            Role::Investigate,
        )
        .unwrap();
        assert_eq!((r.kind, r.decision), (ReportKind::Triage, Some(TriageDecision::Dispute)));
        for bad in [
            r#"{"type":"triage","summary":"no decision"}"#,
            r#"{"type":"triage","decision":"maybe","summary":"x"}"#,
        ] {
            assert!(parse_report(&wrap(bad), Role::Investigate).is_err(), "{bad}");
        }
        assert!(matches!(
            parse_report(&wrap(r#"{"type":"triage","decision":"fix","summary":"x"}"#), Role::Review),
            Err(ReportError::WrongKind { .. })
        ));
    }

    #[test]
    fn implementation_reports_name_their_test_commands() {
        let r = parse_report(
            &wrap(
                r#"{"type":"implementation","summary":"done","tests":[
                {"kind":"unit","command":["cargo","test","--lib"]},
                {"kind":"browser","command":["npx","playwright","test"],"name":"UI","timeout_secs":600}]}"#,
            ),
            Role::Implement,
        )
        .unwrap();
        assert_eq!(r.tests.len(), 2);
        assert_eq!((r.tests[1].kind, r.tests[1].timeout_secs), (TestKind::Browser, Some(600)));
        for bad in [
            r#"{"type":"implementation","summary":"x","tests":[{"kind":"unit","command":[]}]}"#,
            r#"{"type":"implementation","summary":"x","tests":[{"kind":"unit","command":["a",""]}]}"#,
            r#"{"type":"implementation","summary":"x","tests":[{"kind":"smoke","command":["a"]}]}"#,
        ] {
            assert!(parse_report(&wrap(bad), Role::Implement).is_err(), "{bad}");
        }
    }

    /// The real stall of 2026-12-02: a findings report that also proposed
    /// subtasks was rejected whole, three turns in a row. A misplaced field is
    /// dropped and named; the report counts.
    #[test]
    fn a_misplaced_field_is_dropped_not_the_report() {
        for (json, role, field) in [
            (
                r#"{"type":"findings","summary":"x","proposed_subtasks":[{"title":"a"}]}"#,
                Role::Investigate,
                "proposed_subtasks",
            ),
            (
                r#"{"type":"findings","summary":"x","tests":[{"kind":"unit","command":["a"]}]}"#,
                Role::Investigate,
                "tests",
            ),
            (r#"{"type":"findings","summary":"x","result":"approved"}"#, Role::Investigate, "result"),
            (r#"{"type":"findings","decision":"fix","summary":"x"}"#, Role::Investigate, "decision"),
            (
                r#"{"type":"triage","decision":"fix","summary":"x","findings":[{"severity":"low","title":"t"}]}"#,
                Role::Investigate,
                "findings",
            ),
        ] {
            let r = parse_report(&wrap(json), role).unwrap_or_else(|e| panic!("{json}: {e}"));
            assert!(r.proposed_subtasks.is_empty() || r.kind == ReportKind::Proposal, "{json}");
            assert!(
                r.unexpected_fields.iter().any(|f| f.starts_with(field) && f.contains("ignored")),
                "{json}"
            );
        }
        // A needed field is still needed.
        assert!(parse_report(&wrap(r#"{"type":"review","summary":"x"}"#), Role::Review).is_err());
    }
}
