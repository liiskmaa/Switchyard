//! The team's supervisory picture (ADR 0054): Core gathers the facts the pure
//! `organization::status` assesses, from its own records only: each task's
//! latest assignment and its outcome history, the command ledger of that
//! assignment's session (ADR 0051), the session's pending approvals and
//! process, and the usage account (ADR 0053). Nothing is stored: it is rebuilt
//! for every supervision turn, `organizations.get` and watchdog pass.

use std::collections::BTreeMap;

use serde_json::Value;
use switchyard_agents::{AgentProvider, PermissionRequest};
use switchyard_events::EventFilter;
use switchyard_events::redact::redact_string;
use switchyard_protocol::methods::CommandRecord;
use switchyard_storage::tasks::{self as store, AssignmentRecord};
use switchyard_storage::{Connection, StorageError};
use switchyard_tasks::AssignmentStatus;
use switchyard_tasks::organization::OrgState;
use switchyard_tasks::organization::status::{self, Call, CallOutcome, Facts, Thresholds, WorkFacts};
use switchyard_tasks::usage::Totals;
use uuid::Uuid;

use super::TaskService;

/// What an open step's turn runs now (a command and its start) and, if it
/// loops, its repeated failing command in one line.
pub(super) type StepProgress = (Option<(String, i64)>, Option<String>);

impl TaskService {
    /// The facts of every work task of the team rooted at `root`, at `now_ms`.
    pub(super) fn team_facts(
        &self,
        c: &Connection,
        root: Uuid,
        state: &OrgState,
        now_ms: i64,
    ) -> Result<Facts, StorageError> {
        let mut work = BTreeMap::new();
        for t in state.tasks.iter().filter(|t| t.parent.is_some()) {
            let Some(task_id) = t.task_id else { continue };
            let list: Vec<AssignmentRecord> = store::assignments_for_task(c, task_id)?
                .into_iter()
                .filter(|a| a.step_key.as_deref().is_some_and(|k| k.starts_with("org:")))
                .collect();
            let Some(last) = list.last() else { continue };
            work.insert(t.key.clone(), self.work_facts(c, &list, last, now_ms)?);
        }
        let mut usage: BTreeMap<String, Totals> = BTreeMap::new();
        for m in super::usage::breakdown(c, root)?.members {
            if let Some(agent) = m.agent {
                usage.entry(agent).or_default().merge(&m.totals);
            }
        }
        Ok(Facts { now_ms, work, usage })
    }

    /// The command running in an open assignment's turn, and its repeated
    /// failing command if it loops (the watchdog, ADR 0054).
    pub(super) fn step_progress(
        &self,
        c: &Connection,
        a: &AssignmentRecord,
        now_ms: i64,
    ) -> Result<StepProgress, StorageError> {
        let f = self.work_facts(c, std::slice::from_ref(a), a, now_ms)?;
        let running = status::running_command(&f.calls).map(|(c, at)| (c.to_owned(), at));
        let repeating =
            status::repeating(&f.calls, Thresholds::default().repeat_min).and_then(|s| status::describe(&s));
        Ok((running, repeating))
    }

    fn work_facts(
        &self,
        c: &Connection,
        list: &[AssignmentRecord],
        last: &AssignmentRecord,
        now_ms: i64,
    ) -> Result<WorkFacts, StorageError> {
        let failed_turns_in_row = u32::try_from(
            list.iter()
                .rev()
                .skip_while(|a| a.status == AssignmentStatus::Active)
                .take_while(|a| a.status == AssignmentStatus::Failed)
                .count(),
        )
        .unwrap_or(u32::MAX);
        let started = last.started_at_ms.unwrap_or(last.created_at_ms);
        let mut f = WorkFacts { failed_turns_in_row, started_ms: Some(started), ..WorkFacts::default() };
        let Some(sid) = last.session_id else { return Ok(f) };
        let rec = switchyard_storage::sessions::get(c, sid)?;
        f.session_alive = rec.state.is_live() && self.agents.is_attached(sid);
        // A session can serve later assignments: an ended one's activity ends with it.
        f.last_activity_ms = Some(match last.ended_at_ms {
            Some(end) => rec.last_activity_at_ms.min(end),
            None => rec.last_activity_at_ms,
        });
        if last.ended_at_ms.is_none() {
            f.pending_approval_ms = super::watchdog::oldest_pending_approval(c, &[sid])?;
        }
        let events = assignment_tool_events(c, last, sid)?;
        let provider: Option<AgentProvider> = last.provider.parse().ok();
        let until = last.ended_at_ms.unwrap_or(i64::MAX);
        f.calls = crate::agents::commands::project(&events, rec.state.is_live(), now_ms)
            .into_iter()
            .filter(|r| r.started_at_ms >= started && r.started_at_ms <= until)
            .map(|r| call(r, provider, &rec.cwd))
            .collect();
        Ok(f)
    }
}

/// The session's tool events from the assignment's start on: only its own
/// turn's, read in pages (a resumed session keeps its earlier assignments'
/// events, which are skipped by `seq`, not read and filtered).
fn assignment_tool_events(
    c: &Connection,
    a: &AssignmentRecord,
    session: Uuid,
) -> Result<Vec<switchyard_events::EventEnvelope>, StorageError> {
    const PAGE: u32 = 1000;
    let started = switchyard_storage::events::read(
        c,
        &EventFilter {
            task_id: Some(a.task_id),
            event_types: vec!["task.assignment_started".into()],
            limit: 10_000,
            ..EventFilter::default()
        },
    )?;
    let from = started
        .iter()
        .rfind(|e| e.payload.get("assignment_id").and_then(Value::as_str) == Some(a.id.to_string().as_str()))
        .map_or(0, |e| e.seq);
    let mut out = Vec::new();
    let mut after = from;
    loop {
        let page = switchyard_storage::events::read(
            c,
            &EventFilter {
                session_id: Some(session),
                after_seq: Some(after),
                event_types: crate::agents::commands::TOOL_EVENTS.iter().map(|s| (*s).to_owned()).collect(),
                limit: PAGE,
                ..EventFilter::default()
            },
        )?;
        let full = page.len() == PAGE as usize;
        if let Some(e) = page.last() {
            after = e.seq;
        }
        out.extend(page);
        if !full {
            return Ok(out);
        }
    }
}

/// One ledger entry as the assessment sees it. The adapter's own classifier
/// says whether the tool changes files (provider-independent).
fn call(r: CommandRecord, provider: Option<AgentProvider>, cwd: &str) -> Call {
    let failed_exit = r.exit_code.is_some_and(|e| e != 0);
    let outcome = match r.status.as_str() {
        "succeeded" if failed_exit => CallOutcome::Failed,
        "succeeded" => CallOutcome::Succeeded,
        "failed" => CallOutcome::Failed,
        "rejected" => CallOutcome::Rejected,
        "running" => CallOutcome::Running,
        _ => CallOutcome::Unfinished,
    };
    let (changes_files, paths) = match (provider, r.command.is_some()) {
        (Some(p), false) => {
            let mut input = r.input.clone();
            // Only to classify what the call was (never an approval): the ACP
            // classifier refuses requests without a one-time option, which a
            // ledger entry does not carry.
            if p == AgentProvider::Gemini
                && let Some(o) = input.as_object_mut()
            {
                o.insert("can_allow_once".into(), Value::Bool(true));
            }
            let op = switchyard_agents::classify(
                p,
                &PermissionRequest {
                    native_request_id: String::new(),
                    tool_name: r.tool.clone(),
                    tool_use_id: None,
                    input,
                    description: None,
                    details: Value::Null,
                },
            );
            let root = format!("{}/", cwd.trim_end_matches('/'));
            let paths = op.paths.iter().map(|p| p.strip_prefix(&root).unwrap_or(p).to_owned()).collect();
            (op.category.is_mutation(), paths)
        }
        _ => (false, Vec::new()),
    };
    let key = match &r.command {
        Some(c) => c.split_whitespace().collect::<Vec<_>>().join(" "),
        None => format!("{} {}", r.tool, r.input),
    };
    // Commands are redacted when journaled (ADR 0051); again, as they reach a prompt.
    let label = redact_string(r.command.clone().unwrap_or_else(|| r.tool.clone()));
    Call {
        shell: r.command.is_some(),
        key,
        label,
        outcome,
        exit_code: r.exit_code,
        started_ms: r.started_at_ms,
        ended_ms: r.ended_at_ms,
        changes_files,
        paths,
    }
}
