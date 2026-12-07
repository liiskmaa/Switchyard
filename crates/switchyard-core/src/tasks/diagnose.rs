//! The diagnostician (ADR 0050): when a workflow or team has waited for the
//! user for a while, Core builds a case file from its own records (the wait,
//! the state, the task's journal, the agents' last words, the Git changes),
//! asks an independent read-only agent (another provider than the one at work
//! when one is installed) why it stopped, journals the answer
//! (`task.diagnosed`) and takes at most the safe remedies: one Resume, or the
//! diagnosis handed to a team's lead. Each distinct wait is diagnosed once.
//! Nothing is approved, completed, committed or answered from a diagnosis.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;
use switchyard_events::{DomainEvent, EventEnvelope, EventFilter, now_ms};
use switchyard_protocol::ProtocolError;
use switchyard_protocol::methods::DiagnosisResult;
use switchyard_protocol::model::{DiagnosisBug, DiagnosisInfo};
use switchyard_storage::organizations as org_store;
use switchyard_storage::tasks as store;
use switchyard_storage::workflows as wf_store;
use switchyard_storage::{Connection, StorageError};
use switchyard_tasks::diagnosis::{self as dx, Act, Case, Diagnosis, Wait};
use switchyard_tasks::organization::{self as org, OrgState};
use switchyard_tasks::watchdog::Kind;
use uuid::Uuid;

use super::TaskService;
use crate::handlers::errors;
use crate::journal::{commit_checked, draft};

/// A diagnosis runs at most this long.
const TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_DIFF: usize = 12_000;
/// Journal lines in the case file.
const EVENTS: usize = 80;
/// Agent sessions whose last words are in the case file.
const SESSIONS: usize = 3;
const MAX_TURN_TEXT: usize = 5_000;
/// Event types that are noise in a case file (the agents' words come separately).
const NOISE: [&str; 2] = ["task.stuck_changed", "task.diagnosed"];

/// The diagnoses journaled for a task, oldest first.
fn diagnosed(c: &Connection, task: Uuid) -> Result<Vec<EventEnvelope>, StorageError> {
    switchyard_storage::events::read(
        c,
        &EventFilter {
            task_id: Some(task),
            event_types: vec!["task.diagnosed".into()],
            limit: 200,
            ..EventFilter::default()
        },
    )
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// One journal line: time, type and a compact payload.
fn line(e: &EventEnvelope) -> String {
    let secs = e.occurred_at_ms / 1000;
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    format!("{h:02}:{m:02}:{s:02} UTC {}: {}", e.event_type, clip(&e.payload.to_string(), 400))
}

/// What the case file is built from, read in one storage call.
struct Gathered {
    case: Case,
    kind: Kind,
    /// The provider at work (the lead's, or the last step's): the diagnostician is another one.
    working_provider: String,
    workspace_id: Option<Uuid>,
}

fn gather(c: &Connection, task_id: Uuid) -> Result<Option<Gathered>, StorageError> {
    let Some(w) = wf_store::find_workflow(c, task_id)? else { return Ok(None) };
    let task = store::get_task(c, task_id)?;
    let team = w.definition == org::DEFINITION;
    let mut task_ids = vec![task_id];
    // (session, label): whose last words go in the case file.
    let mut sessions: Vec<(Uuid, String)> = Vec::new();
    let (state_text, resume_action, mut working_provider) = if team {
        let Some(rec) = org_store::find(c, task_id)? else { return Ok(None) };
        let state: OrgState =
            serde_json::from_value(rec.state.clone()).map_err(|e| StorageError::Corrupt(e.to_string()))?;
        for t in &state.tasks {
            if let Some(id) = t.task_id.filter(|id| *id != task_id) {
                task_ids.push(id);
            }
        }
        for (agent, s) in &state.sessions {
            sessions.push((*s, format!("supervisor {agent}")));
        }
        let lead = state.agents.iter().find(|a| a.reports_to.is_none()).map(|a| a.provider.clone());
        (dx::team_state(&state), None, lead.unwrap_or_default())
    } else {
        let state: switchyard_tasks::workflow::WorkflowState =
            serde_json::from_value(w.state.clone()).map_err(|e| StorageError::Corrupt(e.to_string()))?;
        let text = serde_json::to_string_pretty(&w.state).unwrap_or_default();
        (clip(&text, 8_000), super::workflow::resume_text(&state), String::new())
    };
    for t in &task_ids {
        for a in store::assignments_for_task(c, *t)? {
            if let Some(s) = a.session_id {
                let label = a.step_key.clone().unwrap_or_else(|| a.role.as_str().to_owned());
                sessions.push((s, format!("{label} ({})", a.provider)));
            }
        }
    }
    // The newest sessions by activity.
    let mut active: Vec<(i64, Uuid, String, String)> = Vec::new();
    for (s, label) in sessions {
        if active.iter().any(|(_, id, _, _)| *id == s) {
            continue;
        }
        if let Ok(rec) = switchyard_storage::sessions::get(c, s) {
            active.push((rec.last_activity_at_ms, s, label, rec.provider.as_str().to_owned()));
        }
    }
    active.sort_by_key(|(at, ..)| std::cmp::Reverse(*at));
    if working_provider.is_empty() {
        working_provider = active.first().map(|(_, _, _, p)| p.clone()).unwrap_or_default();
    }
    let mut turns = Vec::new();
    for (_, s, label, _) in active.into_iter().take(SESSIONS) {
        let said = switchyard_storage::events::read_newest(
            c,
            &EventFilter {
                session_id: Some(s),
                event_types: vec!["agent.message".into(), "agent.turn_completed".into()],
                limit: 4,
                ..EventFilter::default()
            },
        )?;
        let mut text = String::new();
        for e in said {
            match e.event_type.as_str() {
                "agent.message" => {
                    text.push_str(str_of(&e.payload, "text").unwrap_or_default());
                    text.push('\n');
                }
                _ => {
                    let p = &e.payload;
                    if p.get("success") == Some(&Value::Bool(false)) {
                        text.push_str(&format!(
                            "[the turn failed: {}{}]\n",
                            str_of(p, "reason").unwrap_or("no reason"),
                            p.get("failure").map(|f| format!(" — {f}")).unwrap_or_default()
                        ));
                    }
                }
            }
        }
        if !text.trim().is_empty() {
            // The end of what was said matters most.
            let n = text.chars().count();
            let tail: String =
                if n > MAX_TURN_TEXT { text.chars().skip(n - MAX_TURN_TEXT).collect() } else { text };
            turns.push((label, tail));
        }
    }
    // The journal of the task and the team's subtasks, newest last.
    let mut events: BTreeMap<i64, String> = BTreeMap::new();
    for t in &task_ids {
        let filter = EventFilter { task_id: Some(*t), limit: EVENTS as u32, ..EventFilter::default() };
        for e in switchyard_storage::events::read_newest(c, &filter)? {
            if !NOISE.contains(&e.event_type.as_str()) {
                events.insert(e.seq, line(&e));
            }
        }
    }
    let skip = events.len().saturating_sub(EVENTS);
    let mut objective = task.description.clone().unwrap_or_default();
    if objective.chars().count() > 12_000 {
        objective = format!("{}… (the description goes on)", clip(&objective, 12_000));
    }
    Ok(Some(Gathered {
        case: Case {
            team,
            title: task.title.clone(),
            objective,
            status: w.status.clone(),
            reason: w.reason.clone().unwrap_or_default(),
            state: state_text,
            events: events.into_values().skip(skip).collect(),
            turns,
            changes: String::new(),
            resume_action,
        },
        kind: if team { Kind::Team } else { Kind::Workflow },
        working_provider,
        workspace_id: w.workspace_id,
    }))
}

impl TaskService {
    /// Starts a diagnosis of the task's wait if one is due and none runs.
    pub(super) fn maybe_diagnose(&self, task_id: Uuid, wait: Wait, now: i64) {
        let after = self.watchdog_limits.diagnose_after_ms;
        {
            let f = self.findings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // One read-only side session at a time: not while the goal check runs.
            if f.diag_running.contains(&task_id) || f.goal_running.contains(&task_id) {
                return;
            }
        }
        // Cheap checks before reading the journal.
        if dx::due(&wait, now, after, None, 0).is_none() {
            return;
        }
        let svc = self.clone();
        tokio::spawn(async move {
            let past = svc.storage.call(move |c| diagnosed(c, task_id)).await;
            let Ok(past) = past else { return };
            let last = past.last().and_then(|e| str_of(&e.payload, "signature").map(str::to_owned));
            let Some(signature) = dx::due(&wait, now, after, last.as_deref(), past.len()) else { return };
            {
                let mut f = svc.findings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                // A wait whose diagnosis failed is not tried again (until Core restarts).
                if f.diag_failed.get(&task_id).is_some_and(|(s, _)| *s == signature)
                    || !f.diag_running.insert(task_id)
                {
                    return;
                }
            }
            let resumed = past
                .iter()
                .filter(|e| str_of(&e.payload, "applied").is_some_and(|a| a.starts_with("Resumed")))
                .count();
            let result =
                tokio::time::timeout(TIMEOUT, svc.diagnose(task_id, wait.kind, signature.clone(), resumed))
                    .await;
            let failed = match result {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(e),
                Err(_) => Some("the diagnosis took longer than 10 minutes".to_owned()),
            };
            let mut f = svc.findings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            f.diag_running.remove(&task_id);
            match failed {
                Some(e) => {
                    tracing::warn!(%task_id, error = %e, "the diagnosis gave no answer");
                    f.diag_failed.insert(task_id, (signature, e));
                }
                None => {
                    f.diag_failed.remove(&task_id);
                }
            }
        });
    }

    async fn diagnose(
        &self,
        task_id: Uuid,
        kind: Kind,
        signature: String,
        resumed: usize,
    ) -> Result<(), String> {
        let g = self
            .storage
            .call(move |c| gather(c, task_id))
            .await
            .map_err(|e| errors::storage(e).message)?
            .ok_or("the task has no workflow")?;
        let mut case = g.case;
        case.changes = match g.workspace_id {
            Some(id) => match self.workspaces.record(id).await {
                Ok(w) => match self.workspaces.changes_text(&w, MAX_DIFF).await {
                    Ok(Some(t)) => t,
                    Ok(None) => "No changes yet.".into(),
                    Err(e) => format!("Could not read the changes: {e}"),
                },
                Err(e) => format!("Could not read the workspace: {}", e.message),
            },
            None => "The work has no workspace.".into(),
        };
        let (provider, by) =
            self.referee(&g.working_provider).await.ok_or("no agent is available for the diagnosis")?;
        let prompt = format!("{}\nTask id: {task_id}\n", dx::render_prompt(&case));
        let text = self.side_turn(task_id, provider, &by, prompt).await?;
        let d = dx::parse(&text, g.kind)?;
        // The user may have acted while it ran: act only on the same wait.
        let still = self
            .storage
            .call(move |c| wf_store::find_workflow(c, task_id))
            .await
            .map_err(|e| errors::storage(e).message)?
            .is_some_and(|w| {
                w.status == "waiting"
                    && w.reason.as_deref().map(dx::signature).as_deref() == Some(signature.as_str())
            });
        let applied = if still {
            match dx::automatic(&d, kind, resumed) {
                None => None,
                Some(Act::Resume) => {
                    // A team resumes only if it still waits: a pause the user made
                    // meanwhile outranks the diagnosis (ADR 0058).
                    let resumed = if kind == Kind::Team {
                        let input = org::Input::ResumeWaiting { now_ms: now_ms() };
                        match self.apply_org(task_id, input, None).await {
                            Ok(()) if self.gate.is_closed(task_id) => Err(ProtocolError::new(
                                switchyard_protocol::ErrorCode::InvalidState,
                                "the user paused the team meanwhile; it stays paused",
                            )),
                            other => other,
                        }
                    } else {
                        self.resume_workflow(task_id, "diagnostician".into()).await.map(|_| ())
                    };
                    Some(match resumed {
                        Ok(_) => {
                            format!("Resumed the {}.", if kind == Kind::Team { "team" } else { "workflow" })
                        }
                        Err(e) => format!("Tried to resume, but: {}", e.message),
                    })
                }
                Some(Act::Advise(text)) => {
                    let input = org::Input::Advise { text, now_ms: now_ms() };
                    Some(match self.apply_org(task_id, input, None).await {
                        Ok(()) => "Handed the diagnosis to the lead.".to_owned(),
                        Err(e) => format!("Tried to hand the diagnosis to the lead, but: {}", e.message),
                    })
                }
            }
        } else {
            Some("Nothing: the work moved on while it was diagnosed.".to_owned())
        };
        self.record_diagnosis(task_id, signature, &d, by, applied).await.map_err(|e| e.message)
    }

    async fn record_diagnosis(
        &self,
        task: Uuid,
        signature: String,
        d: &Diagnosis,
        by: String,
        applied: Option<String>,
    ) -> Result<(), ProtocolError> {
        let diagnosis = serde_json::to_value(d).unwrap_or(Value::Null);
        commit_checked(&self.storage, &self.bus, move |tx| {
            let t = store::get_task(tx, task)?;
            let event = DomainEvent::TaskDiagnosed { signature, diagnosis, by, applied };
            Ok(Ok(((), vec![draft(event, &super::task_context(&t))?])))
        })
        .await
    }

    /// The diagnosis of the task's current wait, whether one runs, and why
    /// the last attempt for this wait gave none.
    pub async fn diagnosis(&self, task_id: Uuid) -> Result<DiagnosisResult, ProtocolError> {
        let (w, past) = self
            .storage
            .call(move |c| Ok((wf_store::find_workflow(c, task_id)?, diagnosed(c, task_id)?)))
            .await
            .map_err(errors::storage)?;
        let current = w.filter(|w| w.status == "waiting").and_then(|w| w.reason).map(|r| dx::signature(&r));
        let (running, failed) = {
            let f = self.findings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (f.diag_running.contains(&task_id), f.diag_failed.get(&task_id).cloned())
        };
        let Some(current) = current else {
            return Ok(DiagnosisResult { diagnosis: None, running, last_error: None });
        };
        let found = past.iter().rev().find(|e| str_of(&e.payload, "signature") == Some(current.as_str()));
        let diagnosis = found.and_then(|e| {
            let d: Diagnosis = serde_json::from_value(e.payload.get("diagnosis")?.clone()).ok()?;
            Some(DiagnosisInfo {
                cause: d.cause.as_str().into(),
                summary: d.summary,
                evidence: d.evidence,
                remedy: d.remedy.as_str().into(),
                message: d.message,
                bug: d.bug.map(|b| DiagnosisBug {
                    title: b.title,
                    observed: b.observed,
                    expected: b.expected,
                    reproduce: b.reproduce,
                }),
                by: str_of(&e.payload, "by").unwrap_or_default().into(),
                applied: str_of(&e.payload, "applied").map(str::to_owned),
                at_ms: e.occurred_at_ms,
            })
        });
        let last_error = failed.filter(|(s, _)| *s == current).map(|(_, e)| e);
        Ok(DiagnosisResult { diagnosis, running, last_error })
    }
}
